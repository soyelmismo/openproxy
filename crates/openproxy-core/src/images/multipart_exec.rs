//! Execution loop for multipart image requests and Horde img2img handling.

use openproxy_adapters::adapters::ProviderAdapterEnum;
use openproxy_adapters::upstream::{
    CancellationToken, TimeoutProfile, UpstreamClient, UpstreamRequest, UpstreamResponse,
};
use openproxy_types::{
    CoreError, ImageGenerationRequest, ImageGenerationResponse, Result, ids::ApiKeyId,
};

use crate::images::multipart::{
    ImageMultipartKind, ImageServiceContext, ParsedImageMultipartBody,
    dispatch_image_multipart_request,
};
use crate::images::png_mask::extract_png_alpha_mask;
use crate::images::shared::{ImageTargetExecConfig, execute_image_targets};
use crate::unary::{UnaryDeps, apply_adapter_headers};

pub(crate) fn select_horde_source_image(
    body: &ParsedImageMultipartBody,
) -> Option<&crate::images::multipart::MultipartFile> {
    body.files
        .iter()
        .find(|f| f.name == "image" || f.name == "image[]" || f.name == "file")
        .or_else(|| body.files.first())
}

pub(crate) async fn dispatch_horde_img2img(
    upstream_client: &std::sync::Arc<UpstreamClient>,
    adapter: &ProviderAdapterEnum,
    api_key: &str,
    upstream_model_id: &str,
    body: &ParsedImageMultipartBody,
    _kind: ImageMultipartKind,
    zdr: bool,
) -> Result<(UpstreamResponse, String)> {
    let base_url = adapter.config().base_url.as_str();
    let upstream_url = format!("{base_url}/generate/async");

    let ProviderAdapterEnum::Horde(_) = adapter else {
        return Err(CoreError::Internal("expected horde adapter".into()));
    };

    let source_image = select_horde_source_image(body)
        .ok_or_else(|| CoreError::Validation("missing source image for horde img2img".into()))?;

    fn zeroize_opt_string(opt: &mut Option<String>) {
        if let Some(s) = opt {
            openproxy_types::zdr::zeroize_string(s);
        }
    }

    use base64::Engine as _;
    let source_image_b64 = crate::unary::ZeroizeGuard::new(
        base64::engine::general_purpose::STANDARD.encode(&source_image.bytes),
        zdr,
        openproxy_types::zdr::zeroize_string,
    );

    let explicit_mask_b64 = body
        .files
        .iter()
        .find(|f| f.name == "mask")
        .map(|f| base64::engine::general_purpose::STANDARD.encode(&f.bytes));

    let source_mask_b64: crate::unary::ZeroizeGuard<Option<String>, fn(&mut Option<String>)> =
        match explicit_mask_b64 {
            Some(mask) => crate::unary::ZeroizeGuard::new(Some(mask), zdr, zeroize_opt_string),
            None => {
                let src_bytes = source_image.bytes.clone();
                tokio::task::spawn_blocking(move || {
                    let src_guard = crate::unary::ZeroizeGuard::new(
                        src_bytes,
                        zdr,
                        crate::unary::zeroize_bytes,
                    );
                    let extracted = extract_png_alpha_mask(&src_guard).map(|m| {
                        let m_guard = crate::unary::ZeroizeGuard::new(
                            m,
                            zdr,
                            openproxy_types::zdr::zeroize_vec_u8,
                        );
                        base64::engine::general_purpose::STANDARD.encode(&*m_guard)
                    });
                    crate::unary::ZeroizeGuard::new(
                        extracted,
                        zdr,
                        zeroize_opt_string as fn(&mut Option<String>),
                    )
                })
                .await
                .unwrap_or_else(|_| crate::unary::ZeroizeGuard::new(None, zdr, zeroize_opt_string))
            }
        };

    let mut prompt_ref: Option<&str> = None;
    let mut negative_prompt_ref: Option<&str> = None;
    let (mut size, mut quality) = (None, None);
    let (mut n, mut seed, mut denoising_strength) = (None, None, None);
    let mut source_processing = None;

    for (k, v) in &body.form_fields {
        match k.as_str() {
            "prompt" => prompt_ref = Some(v.as_str()),
            "negative_prompt" => negative_prompt_ref = Some(v.as_str()),
            "size" => size = Some(v.clone()),
            "quality" => quality = Some(v.clone()),
            "n" => {
                if let Ok(parsed_n) = v.trim().parse::<u32>() {
                    n = Some(n.unwrap_or(0).max(parsed_n.max(1)));
                }
            }
            "seed" => seed = v.parse::<u64>().ok(),
            "denoising_strength" | "strength" => denoising_strength = v.parse::<f32>().ok(),
            "source_processing" => source_processing = Some(v.as_str()),
            _ => {}
        }
    }
    let prompt = prompt_ref.unwrap_or_default().to_string();
    let negative_prompt = negative_prompt_ref.map(str::to_string);

    let mut post_processing_list = Vec::new();
    for (k, v) in &body.form_fields {
        if k == "post_processing" || k == "post_processing[]" || k == "post" {
            for part in v.split(',') {
                let trimmed = part.trim();
                if !trimmed.is_empty() && !post_processing_list.contains(&trimmed.to_string()) {
                    post_processing_list.push(trimmed.to_string());
                }
            }
        }
    }
    let post_processing = if post_processing_list.is_empty() {
        None
    } else {
        Some(post_processing_list.into_boxed_slice())
    };

    let dummy_req = crate::unary::ZeroizeGuard::new(
        ImageGenerationRequest {
            prompt,
            model: upstream_model_id.to_string(),
            n,
            quality,
            response_format: None,
            output_format: None,
            output_compression: None,
            background: None,
            moderation: None,
            size,
            style: None,
            user: None,
            safety_identifier: None,
            stream: None,
            partial_images: None,
            aspect_ratio: None,
            seed,
            negative_prompt,
            post_processing,
        },
        zdr,
        openproxy_types::zdr::zeroize_image_generation_request,
    );

    let payload = openproxy_adapters::adapters::horde::HordeAdapter::build_horde_payload_borrowed(
        &dummy_req,
        upstream_model_id,
        Some(source_image_b64.as_str()),
        source_mask_b64.as_deref(),
        source_processing,
        denoising_strength,
        zdr,
    )?;
    let _payload_guard =
        crate::unary::ZeroizeGuard::new(payload.clone(), zdr, crate::unary::zeroize_bytes);

    let mut upstream_req = UpstreamRequest::post_json(&upstream_url, payload);
    apply_adapter_headers(
        &mut upstream_req,
        adapter,
        api_key,
        upstream_model_id,
        false,
    );

    let cancel = CancellationToken::new();
    let resp = upstream_client
        .call(upstream_req, TimeoutProfile::Quota, cancel)
        .await
        .map_err(|e| CoreError::UpstreamConnection(format!("{upstream_url}: {e:?}")))?;

    Ok((resp, upstream_url))
}

/// Image count requested by a multipart body (`n` field), or `None` when the
/// field is present but unparseable.
///
/// The API default — and what upstreams generate for `n = 0` — is one image.
fn multipart_image_count(body: &ParsedImageMultipartBody) -> Option<u32> {
    let mut max_count: Option<u32> = None;
    for (key, raw) in &body.form_fields {
        if key == "n" {
            let parsed = raw.trim().parse::<u32>().ok()?;
            let normalized = parsed.max(1);
            max_count = Some(max_count.map_or(normalized, |prev| prev.max(normalized)));
        }
    }
    Some(max_count.unwrap_or(1))
}

pub(crate) async fn execute_image_multipart(
    ctx: ImageServiceContext<'_>,
    body: ParsedImageMultipartBody,
    kind: ImageMultipartKind,
    api_key_id: Option<ApiKeyId>,
    recording: bool,
    zdr: bool,
) -> Result<ImageGenerationResponse> {
    let effective_recording = recording && !zdr;
    let body = crate::unary::ZeroizeGuard::new(
        body,
        zdr,
        crate::images::multipart::zeroize_parsed_image_multipart_body,
    );
    // The requested image count is the only persistible billable quantity for
    // this endpoint. `None` means the field was present but not a number: a
    // prepaid request then has no bound and is refused instead of guessed.
    let images = multipart_image_count(&body);
    let response_format = body
        .form_fields
        .iter()
        .find(|(k, _)| k == "response_format")
        .map(|(_, v)| v.as_str());
    let body_ref: &ParsedImageMultipartBody = &body;
    let upstream_client = ctx.upstream_client;

    execute_image_targets(
        UnaryDeps {
            db_pool: ctx.db_pool,
            adapters: ctx.adapters,
            upstream_client: ctx.upstream_client,
            circuit_breaker: ctx.circuit_breaker,
            master_key: ctx.master_key,
        },
        ImageTargetExecConfig {
            model_name: &body.model_name,
            api_key_id,
            requested_images: images,
            response_format,
            log_prefix: "Image multipart",
            horde_err_prefix: "horde img2img",
            success_label: "Image multipart request",
            zdr,
        },
        |dt| async move {
            if dt.target.provider.as_str() == "horde" {
                dispatch_horde_img2img(
                    upstream_client,
                    dt.adapter,
                    &dt.api_key,
                    &dt.effective_upstream_model,
                    body_ref,
                    kind,
                    zdr,
                )
                .await
            } else {
                let target_url = match kind {
                    ImageMultipartKind::Edit => dt.adapter.build_image_edits_url(),
                    ImageMultipartKind::Variation => dt.adapter.build_image_variations_url(),
                };
                let resp = dispatch_image_multipart_request(
                    upstream_client,
                    dt.adapter,
                    &target_url,
                    &dt.api_key,
                    &dt.target.upstream_model,
                    body_ref,
                    zdr,
                )
                .await?;
                Ok((resp, target_url))
            }
        },
        |parsed| {
            if effective_recording {
                (None, serde_json::to_value(parsed).ok())
            } else {
                (None, None)
            }
        },
    )
    .await
}
