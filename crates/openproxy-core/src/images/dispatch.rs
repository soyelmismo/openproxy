//! Image generation request dispatch and execution.

use std::sync::Arc;

use openproxy_adapters::adapters::ProviderAdapterEnum;
use openproxy_adapters::upstream::{UpstreamClient, UpstreamResponse};
use openproxy_db::DbPool;
use openproxy_db::secrets::MasterKey;
use openproxy_pipeline::circuit_breaker::CircuitBreakerRegistry;
use openproxy_types::{ImageGenerationRequest, ImageGenerationResponse, Result, ids::ApiKeyId};

use crate::images::shared::{ImageTargetExecConfig, execute_image_targets};
use crate::unary::UnaryDeps;

async fn send_image_payload(
    upstream_client: &Arc<UpstreamClient>,
    adapter: &ProviderAdapterEnum,
    upstream_url: &str,
    api_key: &str,
    upstream_model_id: &str,
    payload: bytes::Bytes,
    zdr: bool,
) -> Result<UpstreamResponse> {
    let _payload_guard =
        crate::unary::ZeroizeGuard::new(payload.clone(), zdr, crate::unary::zeroize_bytes);
    crate::unary::call_unary_upstream(
        upstream_client,
        adapter,
        upstream_url,
        api_key,
        upstream_model_id,
        payload,
        false,
    )
    .await
}

pub async fn dispatch_image_request(
    upstream_client: &Arc<UpstreamClient>,
    adapter: &ProviderAdapterEnum,
    upstream_url: &str,
    api_key: &str,
    upstream_model_id: &str,
    req: &ImageGenerationRequest,
) -> Result<UpstreamResponse> {
    let payload = adapter.format_image_request(req, upstream_model_id)?;
    send_image_payload(
        upstream_client,
        adapter,
        upstream_url,
        api_key,
        upstream_model_id,
        payload,
        false,
    )
    .await
}

pub async fn execute_image_generation(
    db_pool: &DbPool,
    adapters: &[ProviderAdapterEnum],
    upstream_client: &Arc<UpstreamClient>,
    circuit_breaker: &CircuitBreakerRegistry,
    master_key: &MasterKey,
    req: ImageGenerationRequest,
    api_key_id: Option<ApiKeyId>,
) -> Result<ImageGenerationResponse> {
    execute_image_generation_with_recording(
        UnaryDeps {
            db_pool,
            adapters,
            upstream_client,
            circuit_breaker,
            master_key,
        },
        req,
        api_key_id,
        false,
        false,
    )
    .await
}

/// Like [`execute_image_generation`], allowing callers to skip serializing
/// request/response JSON bodies when payload recording is disabled or ZDR is enabled.
pub async fn execute_image_generation_with_recording(
    deps: UnaryDeps<'_>,
    req: ImageGenerationRequest,
    api_key_id: Option<ApiKeyId>,
    recording: bool,
    zdr: bool,
) -> Result<ImageGenerationResponse> {
    let effective_recording = recording && !zdr;
    let req = crate::unary::ZeroizeGuard::new(
        req,
        zdr,
        openproxy_types::zdr::zeroize_image_generation_request,
    );
    // The image count is the only persistible billable quantity: the image
    // price multiplies the `prompt_tokens` slot. An absent or zero `n` is the
    // API default of one image, which is what the upstream will generate.
    let images = req.n.filter(|count| *count > 0).unwrap_or(1);
    let upstream_client = deps.upstream_client;
    let req_ref: &ImageGenerationRequest = &req;

    execute_image_targets(
        deps,
        ImageTargetExecConfig {
            model_name: &req.model,
            api_key_id,
            requested_images: Some(images),
            response_format: req.response_format.as_deref(),
            log_prefix: "Image target",
            horde_err_prefix: "horde generation",
            success_label: "Image request",
            zdr,
        },
        |dt| async move {
            let upstream_url = dt.adapter.build_image_url();
            let payload = dt
                .adapter
                .format_image_request(req_ref, &dt.effective_upstream_model)?;
            let resp = send_image_payload(
                upstream_client,
                dt.adapter,
                &upstream_url,
                &dt.api_key,
                &dt.effective_upstream_model,
                payload,
                zdr,
            )
            .await?;
            Ok((resp, upstream_url))
        },
        |parsed| crate::unary::serialize_recorded_bodies(effective_recording, req_ref, parsed),
    )
    .await
}
