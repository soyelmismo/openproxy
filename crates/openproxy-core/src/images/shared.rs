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
    BudgetQuote, UnaryCreditLease, UnaryTarget, UnaryUsageArgs, map_upstream_status_error,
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
            openproxy_types::emit_stage_event!(
                request_id: attempt.request_id,
                trace_id: attempt.trace_id,
                stage: "failed",
                elapsed_ms: attempt.started.elapsed().as_millis() as u64,
                provider_id: target.provider.as_str(),
                upstream_model_id: target.upstream_model.clone(),
                status_code: status_code,
                error: format!("{err:?}"),
                endpoint_kind: EndpointKind::Image,
            );
            tracing::warn!(
                "{} body read failed: provider={}, error={:?}",
                attempt.log_prefix,
                target.provider,
                err
            );
            return Err(err);
        }
    };

    if status_code >= 400 {
        crate::guarded_unary_target!(record_failure: attempt.circuit_breaker, target);
        let err_text = String::from_utf8_lossy(&body_bytes);
        openproxy_types::emit_stage_event!(
            request_id: attempt.request_id,
            trace_id: attempt.trace_id,
            stage: "failed",
            elapsed_ms: attempt.started.elapsed().as_millis() as u64,
            provider_id: target.provider.as_str(),
            upstream_model_id: target.upstream_model.clone(),
            status_code: status_code,
            error: err_text.to_string(),
            endpoint_kind: EndpointKind::Image,
        );
        tracing::warn!(
            "{} returned error status: provider={}, status={}, body={}",
            attempt.log_prefix,
            target.provider,
            status_code,
            err_text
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
                    openproxy_types::emit_stage_event!(
                        request_id: attempt.request_id,
                        trace_id: attempt.trace_id,
                        stage: "failed",
                        elapsed_ms: attempt.started.elapsed().as_millis() as u64,
                        provider_id: target.provider.as_str(),
                        upstream_model_id: target.upstream_model.clone(),
                        status_code: 504,
                        error: format!("{err:?}"),
                        endpoint_kind: EndpointKind::Image,
                    );
                    tracing::warn!("{} polling failed: {err:?}", attempt.horde_err_prefix);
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
