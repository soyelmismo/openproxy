//! Shared post-dispatch helpers for image generation and multipart edit/variation.

use std::sync::Arc;
use std::time::Instant;

use openproxy_adapters::adapters::ProviderAdapterEnum;
use openproxy_adapters::upstream::{UpstreamClient, UpstreamResponse};
use openproxy_db::DbPool;
use openproxy_pipeline::circuit_breaker::CircuitBreakerRegistry;
use openproxy_types::{
    CoreError, EndpointKind, ImageGenerationResponse, Result,
    ids::{ApiKeyId, RequestId},
};

use crate::images::horde_poll::{HordePollContext, poll_horde_image_generation};
use crate::unary::{
    BudgetQuote, UnaryCharge, UnaryCreditLease, UnaryDeps, UnaryTarget, UnaryUsageArgs,
    map_upstream_status_error, resolve_api_key_async,
};

/// Build the comma-joined Horde model list when multiple Horde targets share an account.
pub(crate) fn effective_horde_model(targets: &[UnaryTarget], target: &UnaryTarget) -> String {
    if target.provider.as_str() == "horde" {
        let horde_models: Vec<&str> = targets
            .iter()
            .filter(|t| t.provider.as_str() == "horde" && t.account_id == target.account_id)
            .map(|t| t.upstream_model.as_str())
            .collect();
        if horde_models.len() > 1 {
            return horde_models.join(",");
        }
    }
    target.upstream_model.clone()
}

pub(crate) struct ImageAttemptContext<'a> {
    pub(crate) request_id: RequestId,
    pub(crate) trace_id: &'a str,
    pub(crate) started: Instant,
    pub(crate) target: &'a UnaryTarget,
    pub(crate) circuit_breaker: &'a CircuitBreakerRegistry,
    pub(crate) log_prefix: &'static str,
    pub(crate) horde_err_prefix: &'static str,
    pub(crate) zdr: bool,
}

pub(crate) struct HordePollArgs<'a> {
    pub(crate) upstream_client: &'a Arc<UpstreamClient>,
    pub(crate) adapter: &'a ProviderAdapterEnum,
    pub(crate) api_key: &'a str,
    pub(crate) response_format: Option<&'a str>,
    pub(crate) has_alternatives: bool,
}

/// Collect, status-check, and parse an upstream image response (including async Horde polling),
/// updating the circuit breaker and emitting stage events uniformly.
pub(crate) async fn collect_and_parse_image_response(
    response: UpstreamResponse,
    attempt: &ImageAttemptContext<'_>,
    horde: HordePollArgs<'_>,
) -> Result<(ImageGenerationResponse, u16)> {
    let target = attempt.target;
    let zdr = attempt.zdr;
    let status_code = response.status.as_u16();
    let raw_body_bytes = match response.collect_zdr(zdr).await {
        Ok(b) => b,
        Err(e) => {
            let err = if zdr {
                CoreError::UpstreamConnection("failed to read image response body".into())
            } else {
                CoreError::UpstreamConnection(format!("read body: {e:?}"))
            };
            crate::guarded_unary_target!(record_failure: attempt.circuit_breaker, target);
            let sanitized = if zdr {
                openproxy_types::zdr::zdr_sanitized_error_summary(&err)
            } else {
                openproxy_types::redaction::sanitize_error_message(&format!("{err:?}"))
            };
            openproxy_types::emit_stage_event!(
                request_id: attempt.request_id,
                trace_id: attempt.trace_id,
                stage: "failed",
                elapsed_ms: attempt.started.elapsed().as_millis() as u64,
                provider_id: target.provider.as_str(),
                upstream_model_id: target.upstream_model.clone(),
                status_code: status_code,
                error: sanitized.clone(),
                endpoint_kind: EndpointKind::Image,
            );
            tracing::warn!(
                "{} body read failed: provider={}, error={}",
                attempt.log_prefix,
                target.provider,
                sanitized
            );
            return Err(err);
        }
    };
    let body_bytes =
        crate::unary::ZeroizeGuard::new(raw_body_bytes, zdr, crate::unary::zeroize_bytes);

    if status_code >= 400 {
        crate::guarded_unary_target!(record_failure: attempt.circuit_breaker, target);
        if zdr {
            let err = map_upstream_status_error(
                status_code,
                target.provider.as_str(),
                &target.upstream_model,
                "",
            );
            let sanitized_err = openproxy_types::zdr::zdr_sanitized_error_summary(&err);
            openproxy_types::emit_stage_event!(
                request_id: attempt.request_id,
                trace_id: attempt.trace_id,
                stage: "failed",
                elapsed_ms: attempt.started.elapsed().as_millis() as u64,
                provider_id: target.provider.as_str(),
                upstream_model_id: target.upstream_model.clone(),
                status_code: status_code,
                error: sanitized_err.clone(),
                endpoint_kind: EndpointKind::Image,
            );
            tracing::warn!(
                "{} returned error status: provider={}, status={}, error={}",
                attempt.log_prefix,
                target.provider,
                status_code,
                sanitized_err
            );
            return Err(err);
        }
        let err_text = String::from_utf8_lossy(&body_bytes);
        let sanitized_err = openproxy_types::redaction::sanitize_error_message(&err_text);
        openproxy_types::emit_stage_event!(
            request_id: attempt.request_id,
            trace_id: attempt.trace_id,
            stage: "failed",
            elapsed_ms: attempt.started.elapsed().as_millis() as u64,
            provider_id: target.provider.as_str(),
            upstream_model_id: target.upstream_model.clone(),
            status_code: status_code,
            error: sanitized_err.clone(),
            endpoint_kind: EndpointKind::Image,
        );
        tracing::warn!(
            "{} returned error status: provider={}, status={}, body={}",
            attempt.log_prefix,
            target.provider,
            status_code,
            sanitized_err
        );
        return Err(map_upstream_status_error(
            status_code,
            target.provider.as_str(),
            &target.upstream_model,
            &err_text,
        ));
    }

    let parsed_response: ImageGenerationResponse = if target.provider.as_str() == "horde" {
        let request_id_str = attempt.request_id.to_string();
        let poll_ctx = HordePollContext {
            request_id: &request_id_str,
            trace_id: attempt.trace_id,
            started: attempt.started,
            response_format: horde.response_format,
            has_alternatives: horde.has_alternatives,
            zdr,
        };
        match poll_horde_image_generation(
            horde.upstream_client,
            horde.adapter,
            horde.api_key,
            &body_bytes,
            poll_ctx,
        )
        .await
        {
            Ok(res) => res,
            Err(e) => {
                let err = if zdr {
                    CoreError::UpstreamConnection(format!(
                        "{} polling failed",
                        attempt.horde_err_prefix
                    ))
                } else {
                    CoreError::UpstreamConnection(format!(
                        "{} error: {e}",
                        attempt.horde_err_prefix
                    ))
                };
                crate::guarded_unary_target!(record_failure: attempt.circuit_breaker, target);
                let sanitized = if zdr {
                    openproxy_types::zdr::zdr_sanitized_error_summary(&err)
                } else {
                    openproxy_types::redaction::sanitize_error_message(&format!("{err:?}"))
                };
                openproxy_types::emit_stage_event!(
                    request_id: attempt.request_id,
                    trace_id: attempt.trace_id,
                    stage: "failed",
                    elapsed_ms: attempt.started.elapsed().as_millis() as u64,
                    provider_id: target.provider.as_str(),
                    upstream_model_id: target.upstream_model.clone(),
                    status_code: 504,
                    error: sanitized.clone(),
                    endpoint_kind: EndpointKind::Image,
                );
                tracing::warn!("{} polling failed: {sanitized}", attempt.horde_err_prefix);
                return Err(err);
            }
        }
    } else {
        match serde_json::from_slice(&body_bytes) {
            Ok(res) => res,
            Err(e) => {
                let err = if zdr {
                    CoreError::Parse("failed to parse image response".into())
                } else {
                    CoreError::Parse(format!("failed to parse image response: {e}"))
                };
                crate::guarded_unary_target!(record_failure: attempt.circuit_breaker, target);
                let sanitized = if zdr {
                    openproxy_types::zdr::zdr_sanitized_error_summary(&err)
                } else {
                    openproxy_types::redaction::sanitize_error_message(&format!("{err:?}"))
                };
                openproxy_types::emit_stage_event!(
                    request_id: attempt.request_id,
                    trace_id: attempt.trace_id,
                    stage: "failed",
                    elapsed_ms: attempt.started.elapsed().as_millis() as u64,
                    provider_id: target.provider.as_str(),
                    upstream_model_id: target.upstream_model.clone(),
                    status_code: status_code,
                    error: sanitized.clone(),
                    endpoint_kind: EndpointKind::Image,
                );
                tracing::warn!(
                    "{} response parse failed: provider={}, error={}",
                    attempt.log_prefix,
                    target.provider,
                    sanitized
                );
                return Err(err);
            }
        }
    };

    crate::guarded_unary_target!(record_success: attempt.circuit_breaker, target);

    openproxy_types::emit_stage_event!(
        request_id: attempt.request_id,
        trace_id: attempt.trace_id,
        stage: "completed",
        elapsed_ms: attempt.started.elapsed().as_millis() as u64,
        provider_id: target.provider.as_str(),
        upstream_model_id: target.upstream_model.clone(),
        status_code: status_code,
        endpoint_kind: EndpointKind::Image,
    );

    Ok((parsed_response, status_code))
}

pub(crate) struct SettleImageUsageArgs<'a> {
    pub(crate) request_id: RequestId,
    pub(crate) api_key_id: Option<ApiKeyId>,
    pub(crate) target: &'a UnaryTarget,
    pub(crate) status_code: u16,
    pub(crate) total_ms: u64,
    pub(crate) requested_images: Option<u32>,
    pub(crate) request_body_json: Option<bytes::Bytes>,
    pub(crate) response_body_json: Option<serde_json::Value>,
    pub(crate) bound: Option<&'a BudgetQuote>,
}

/// Compute delivered image counts/tokens and settle the prepaid credit lease for an image request.
pub(crate) async fn settle_image_usage(
    credit: &mut UnaryCreditLease,
    db_pool: &DbPool,
    parsed_response: &ImageGenerationResponse,
    args: SettleImageUsageArgs<'_>,
) -> Result<()> {
    let delivered_images = crate::images::multipart::effective_delivered_images(
        args.requested_images,
        parsed_response.data.len(),
    );
    let (prompt_tokens, completion_tokens) = match parsed_response.usage.as_ref() {
        Some(u) if u.input_tokens.is_some() || u.output_tokens.is_some() => {
            (u.input_tokens.or(delivered_images), u.output_tokens)
        }
        _ => (delivered_images, None),
    };
    let usage_args = UnaryUsageArgs::from_target(
        args.target,
        EndpointKind::Image,
        args.status_code,
        args.total_ms,
    )
    .with_request_id(args.request_id)
    .with_api_key_id(args.api_key_id)
    .with_tokens(prompt_tokens, completion_tokens)
    .with_json(args.request_body_json, args.response_body_json);
    // The debit rides on this row; persist it before releasing the key.
    credit
        .settle_quoted_owned(db_pool, usage_args, args.bound)
        .await
}

pub(crate) struct ImageTargetExecConfig<'a> {
    pub(crate) model_name: &'a str,
    pub(crate) api_key_id: Option<ApiKeyId>,
    pub(crate) requested_images: Option<u32>,
    pub(crate) response_format: Option<&'a str>,
    pub(crate) log_prefix: &'static str,
    pub(crate) horde_err_prefix: &'static str,
    pub(crate) success_label: &'static str,
    pub(crate) zdr: bool,
}

pub(crate) struct ImageDispatchTarget<'a> {
    pub(crate) adapter: &'a ProviderAdapterEnum,
    pub(crate) api_key: zeroize::Zeroizing<String>,
    pub(crate) target: UnaryTarget,
    pub(crate) effective_upstream_model: String,
}

/// Shared image target resolution, credit admission, failover loop, Horde polling,
/// and usage settlement used by both generation and multipart edit/variation endpoints.
pub(crate) async fn execute_image_targets<'a, F, Fut, R>(
    deps: UnaryDeps<'a>,
    cfg: ImageTargetExecConfig<'_>,
    mut dispatch_target: F,
    record_bodies: R,
) -> Result<ImageGenerationResponse>
where
    F: FnMut(ImageDispatchTarget<'a>) -> Fut,
    Fut: std::future::Future<Output = Result<(UpstreamResponse, String)>>,
    R: Fn(&ImageGenerationResponse) -> (Option<bytes::Bytes>, Option<serde_json::Value>),
{
    let started = Instant::now();

    // Take the key's turn before resolving or dispatching: a second concurrent
    // image request for the same prepaid key must read its balance only after
    // this request's debit is persisted.
    let credit = UnaryCreditLease::admit(deps.db_pool, cfg.api_key_id).await?;

    let routing_plan = match crate::routing::snapshot::resolve_with_options_snap(
        deps.db_pool,
        cfg.model_name,
        None,
        None,
    ) {
        Ok(plan) => plan,
        Err(_) => crate::routing::resolve_routing(deps.db_pool, cfg.model_name).await?,
    };

    let targets = super::resolve_image_targets_async(
        deps.db_pool,
        routing_plan,
        cfg.model_name,
        cfg.api_key_id,
        started,
    )
    .await?;

    let request_id = RequestId::new();
    let mut runner = crate::unary::UnaryTargetRunner::from_targets(deps, targets, started, credit);

    while let Some(next) = runner
        .next_authorized(
            |_| UnaryCharge::Image {
                images: cfg.requested_images,
            },
            |_| None,
        )
        .await
    {
        let target = &next.target;
        let trace_id = format!("{request_id}:{}", next.attempt);
        let has_alternatives = runner
            .targets()
            .iter()
            .skip(next.attempt)
            .any(|t| t.provider.as_str() != "horde");

        openproxy_types::emit_stage_event!(
            request_id: request_id,
            trace_id: trace_id,
            stage: "attempt_started",
            elapsed_ms: runner.started().elapsed().as_millis() as u64,
            provider_id: target.provider.as_str(),
            upstream_model_id: target.upstream_model.clone(),
            endpoint_kind: EndpointKind::Image,
        );

        let api_key = match resolve_api_key_async(
            deps.db_pool,
            deps.master_key,
            target.account_id,
            &target.provider,
        )
        .await
        {
            Ok(k) => zeroize::Zeroizing::new(k),
            Err(e) => {
                runner.record_error(e);
                continue;
            }
        };

        let effective_upstream_model = effective_horde_model(runner.targets(), target);

        let (response, upstream_url) = match dispatch_target(ImageDispatchTarget {
            adapter: next.adapter,
            api_key: api_key.clone(),
            target: target.clone(),
            effective_upstream_model,
        })
        .await
        {
            Ok(res) => res,
            Err(e) => {
                crate::guarded_unary_target!(record_failure: deps.circuit_breaker, target);
                let sanitized = if cfg.zdr {
                    openproxy_types::zdr::zdr_sanitized_error_summary(&e)
                } else {
                    openproxy_types::redaction::sanitize_error_message(&format!("{e:?}"))
                };
                openproxy_types::emit_stage_event!(
                    request_id: request_id,
                    trace_id: trace_id,
                    stage: "failed",
                    elapsed_ms: runner.started().elapsed().as_millis() as u64,
                    provider_id: target.provider.as_str(),
                    upstream_model_id: target.upstream_model.clone(),
                    status_code: 503,
                    error: sanitized.clone(),
                    endpoint_kind: EndpointKind::Image,
                );
                tracing::warn!(
                    "{} failed (connection error): provider={}, error={}",
                    cfg.log_prefix,
                    target.provider,
                    sanitized
                );
                let recorded_err = if cfg.zdr {
                    CoreError::UpstreamConnection(format!(
                        "{} failed (connection error)",
                        cfg.log_prefix
                    ))
                } else {
                    e
                };
                runner.record_error(recorded_err);
                continue;
            }
        };

        let attempt_ctx = ImageAttemptContext {
            request_id,
            trace_id: &trace_id,
            started: runner.started(),
            target,
            circuit_breaker: deps.circuit_breaker,
            log_prefix: cfg.log_prefix,
            horde_err_prefix: cfg.horde_err_prefix,
            zdr: cfg.zdr,
        };
        let horde_args = HordePollArgs {
            upstream_client: deps.upstream_client,
            adapter: next.adapter,
            api_key: &api_key,
            response_format: cfg.response_format,
            has_alternatives,
        };
        let (parsed_response, status_code) =
            match collect_and_parse_image_response(response, &attempt_ctx, horde_args).await {
                Ok(res) => res,
                Err(err) => {
                    runner.record_error(err);
                    continue;
                }
            };

        let total_ms = runner.started().elapsed().as_millis() as u64;
        let (request_body_json, response_body_json) = if cfg.zdr {
            (None, None)
        } else {
            record_bodies(&parsed_response)
        };
        let resp_guard = crate::unary::ZeroizeOnDrop::new(
            parsed_response,
            cfg.zdr,
            openproxy_types::zdr::zeroize_image_generation_response,
        );
        let Some(resp_ref) = resp_guard.as_ref() else {
            return Err(CoreError::Internal("zdr response guard missing".into()));
        };
        settle_image_usage(
            &mut runner.credit,
            deps.db_pool,
            resp_ref,
            SettleImageUsageArgs {
                request_id,
                api_key_id: cfg.api_key_id,
                target,
                status_code,
                total_ms,
                requested_images: cfg.requested_images,
                request_body_json,
                response_body_json,
                bound: next.bound.as_ref(),
            },
        )
        .await?;

        tracing::info!(
            "{} succeeded after {} attempts, url={upstream_url}",
            cfg.success_label,
            next.attempt
        );
        return resp_guard.take();
    }

    Err(runner.into_error())
}
