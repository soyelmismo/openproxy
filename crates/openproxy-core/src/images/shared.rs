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
    let status_code = response.status.as_u16();
    let body_bytes = match response.collect().await {
        Ok(b) => b,
        Err(e) => {
            let err = CoreError::UpstreamConnection(format!("read body: {e:?}"));
            crate::guarded_unary_target!(record_failure: attempt.circuit_breaker, target);
            let sanitized = openproxy_types::redaction::sanitize_error_message(&format!("{err:?}"));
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

    if status_code >= 400 {
        crate::guarded_unary_target!(record_failure: attempt.circuit_breaker, target);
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

    let parsed_response: ImageGenerationResponse =
        if target.provider.as_str() == "horde" || status_code == 202 {
            let request_id_str = attempt.request_id.to_string();
            let poll_ctx = HordePollContext {
                request_id: &request_id_str,
                trace_id: attempt.trace_id,
                started: attempt.started,
                response_format: horde.response_format,
                has_alternatives: horde.has_alternatives,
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
                    let err = CoreError::UpstreamConnection(format!(
                        "{} error: {e}",
                        attempt.horde_err_prefix
                    ));
                    crate::guarded_unary_target!(record_failure: attempt.circuit_breaker, target);
                    let sanitized =
                        openproxy_types::redaction::sanitize_error_message(&format!("{err:?}"));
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
            serde_json::from_slice(&body_bytes)
                .map_err(|e| CoreError::Parse(format!("failed to parse image response: {e}")))?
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
    credit.settle_quoted(db_pool, &usage_args, args.bound).await
}

pub(crate) struct ImageTargetExecConfig<'a> {
    pub(crate) model_name: &'a str,
    pub(crate) api_key_id: Option<ApiKeyId>,
    pub(crate) requested_images: Option<u32>,
    pub(crate) response_format: Option<&'a str>,
    pub(crate) log_prefix: &'static str,
    pub(crate) horde_err_prefix: &'static str,
    pub(crate) success_label: &'static str,
}

pub(crate) struct ImageDispatchTarget {
    pub(crate) adapter: ProviderAdapterEnum,
    pub(crate) api_key: String,
    pub(crate) target: UnaryTarget,
    pub(crate) effective_upstream_model: String,
}

/// Shared image target resolution, credit admission, failover loop, Horde polling,
/// and usage settlement used by both generation and multipart edit/variation endpoints.
pub(crate) async fn execute_image_targets<F, Fut, R>(
    deps: UnaryDeps<'_>,
    cfg: ImageTargetExecConfig<'_>,
    mut dispatch_target: F,
    record_bodies: R,
) -> Result<ImageGenerationResponse>
where
    F: FnMut(ImageDispatchTarget) -> Fut,
    Fut: std::future::Future<Output = Result<(UpstreamResponse, String)>>,
    R: Fn(&ImageGenerationResponse) -> (Option<bytes::Bytes>, Option<serde_json::Value>),
{
    let started = Instant::now();

    // Take the key's turn before resolving or dispatching: a second concurrent
    // image request for the same prepaid key must read its balance only after
    // this request's debit is persisted.
    let mut credit = UnaryCreditLease::admit(deps.db_pool, cfg.api_key_id).await?;

    let routing_plan = crate::routing::resolve_routing(deps.db_pool, cfg.model_name).await?;

    let targets = super::resolve_image_targets_async(
        deps.db_pool,
        routing_plan,
        cfg.model_name,
        cfg.api_key_id,
        started,
    )
    .await?;

    let request_id = RequestId::new();
    let mut last_error = None;
    let mut attempt = 0;

    for target in &targets {
        attempt += 1;
        let trace_id = format!("{request_id}:{attempt}");
        let has_alternatives = targets
            .iter()
            .skip(attempt)
            .any(|t| t.provider.as_str() != "horde");

        crate::guarded_unary_target!(check_async: deps.db_pool, deps.circuit_breaker, target);

        let bound = match credit
            .authorize_dispatch(
                deps.db_pool,
                target,
                UnaryCharge::Image {
                    images: cfg.requested_images,
                },
                None,
            )
            .await
        {
            Ok(bound) => bound,
            Err(error) => {
                last_error = Some(error);
                continue;
            }
        };

        openproxy_types::emit_stage_event!(
            request_id: request_id,
            trace_id: trace_id,
            stage: "attempt_started",
            elapsed_ms: started.elapsed().as_millis() as u64,
            provider_id: target.provider.as_str(),
            upstream_model_id: target.upstream_model.clone(),
            endpoint_kind: EndpointKind::Image,
        );

        let Some(adapter) = deps
            .adapters
            .iter()
            .find(|a| a.id() == &target.provider)
            .cloned()
        else {
            last_error = Some(CoreError::Internal(format!(
                "no adapter registered for provider '{}'",
                target.provider
            )));
            continue;
        };

        let api_key = match resolve_api_key_async(
            deps.db_pool,
            deps.master_key,
            target.account_id,
            &target.provider,
        )
        .await
        {
            Ok(k) => k,
            Err(e) => {
                last_error = Some(e);
                continue;
            }
        };

        let effective_upstream_model = effective_horde_model(&targets, target);

        let (response, upstream_url) = match dispatch_target(ImageDispatchTarget {
            adapter: adapter.clone(),
            api_key: api_key.clone(),
            target: target.clone(),
            effective_upstream_model,
        })
        .await
        {
            Ok(res) => res,
            Err(e) => {
                crate::guarded_unary_target!(record_failure: deps.circuit_breaker, target);
                let sanitized =
                    openproxy_types::redaction::sanitize_error_message(&format!("{e:?}"));
                openproxy_types::emit_stage_event!(
                    request_id: request_id,
                    trace_id: trace_id,
                    stage: "failed",
                    elapsed_ms: started.elapsed().as_millis() as u64,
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
                last_error = Some(e);
                continue;
            }
        };

        let attempt_ctx = ImageAttemptContext {
            request_id,
            trace_id: &trace_id,
            started,
            target,
            circuit_breaker: deps.circuit_breaker,
            log_prefix: cfg.log_prefix,
            horde_err_prefix: cfg.horde_err_prefix,
        };
        let horde_args = HordePollArgs {
            upstream_client: deps.upstream_client,
            adapter: &adapter,
            api_key: &api_key,
            response_format: cfg.response_format,
            has_alternatives,
        };
        let (parsed_response, status_code) =
            match collect_and_parse_image_response(response, &attempt_ctx, horde_args).await {
                Ok(res) => res,
                Err(err) => {
                    last_error = Some(err);
                    continue;
                }
            };

        let total_ms = started.elapsed().as_millis() as u64;
        let (request_body_json, response_body_json) = record_bodies(&parsed_response);
        settle_image_usage(
            &mut credit,
            deps.db_pool,
            &parsed_response,
            SettleImageUsageArgs {
                request_id,
                api_key_id: cfg.api_key_id,
                target,
                status_code,
                total_ms,
                requested_images: cfg.requested_images,
                request_body_json,
                response_body_json,
                bound: bound.as_ref(),
            },
        )
        .await?;

        tracing::info!(
            "{} succeeded after {attempt} attempts, url={upstream_url}",
            cfg.success_label
        );
        return Ok(parsed_response);
    }

    Err(last_error.unwrap_or_else(|| CoreError::Internal("No valid targets found".into())))
}
