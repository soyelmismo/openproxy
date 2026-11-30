//! `POST /v1/images/generations` — OpenAI-compatible image generation endpoint.
//! `POST /v1/images/edits` — OpenAI-compatible image edit endpoint.
//! `POST /v1/images/variations` — OpenAI-compatible image variation endpoint.
//!
//! Delegates routing resolution, credential decryption, upstream dispatch,
//! and usage recording to [`openproxy_core::images`].

use std::sync::Arc;

use axum::{
    Json,
    extract::{FromRequest, Multipart, Request, State},
    http::{HeaderMap, header::CONTENT_TYPE},
    response::{IntoResponse, Response},
};
use openproxy_core::images::{
    MultipartFile, ParsedImageMultipartBody, execute_image_edit, execute_image_generation,
    execute_image_variation,
};
use openproxy_types::{CoreError, images::ImageGenerationRequest};

use crate::{error::ApiError, state::AppState};

/// Hard cap on a remotely-fetched image (`image`/`mask` URL fields).
///
/// Security (OP-01): the fetch used to stream the whole response into RAM
/// (`STREAMING_BODY_LIMIT_BYTES = u64::MAX` via the streaming path), so a
/// single unauthenticated request could bufferize an attacker-controlled
/// amount of memory. 20 MiB comfortably covers any legitimate edit/variation
/// input image while bounding the per-request memory exposure.
const IMAGE_FETCH_LIMIT_BYTES: usize = 20 * 1024 * 1024;

/// Build the `/v1/images` sub-router.
///
/// Security (OP-01): `key_auth_middleware` authenticates the `Authorization`
/// header BEFORE the handlers run, so an unauthenticated client can no longer
/// trigger `fetch_remote_image` (blind SSRF / unbounded download) or have its
/// 64 MiB JSON / multipart body buffered. Model-level authorization still
/// happens in-handler after parsing.
pub fn router(state: &crate::state::AppState) -> axum::Router<AppState> {
    axum::Router::new()
        .route("/generations", axum::routing::post(generate_images))
        .route("/edits", axum::routing::post(edit_images))
        .route("/variations", axum::routing::post(create_image_variation))
        // Security (OP-03): rate limit + per-key concurrency cap — /v1/images
        // previously had no request-rate limiting at all.
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::middleware::rate_limit::rate_limit_middleware,
        ))
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::middleware::auth::key_auth_middleware,
        ))
}

/// `POST /v1/images/generations`.
pub async fn generate_images(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(mut req): Json<ImageGenerationRequest>,
) -> Result<Response, ApiError> {
    if req.prompt.is_empty() {
        return Err(ApiError(CoreError::Validation(
            "prompt cannot be empty".into(),
        )));
    }

    if req.model.is_empty() {
        req.model = "dall-e-2".to_string();
    }

    let api_key_id =
        crate::middleware::auth::authenticate_and_authorize_model(&state, &headers, &req.model)
            .await?;

    let response = call_unary_executor!(execute_image_generation, state, req, api_key_id);

    Ok(Json(response).into_response())
}

fn validate_image_edit_body(body: &ParsedImageMultipartBody) -> Result<(), ApiError> {
    if !body
        .files
        .iter()
        .any(|f| (f.name == "image" || f.name == "image[]") && !f.bytes.is_empty())
    {
        return Err(ApiError(CoreError::Validation(
            "missing or empty 'image' in request body".into(),
        )));
    }

    let has_prompt = body
        .form_fields
        .iter()
        .any(|(k, v)| k == "prompt" && !v.trim().is_empty());
    if !has_prompt {
        return Err(ApiError(CoreError::Validation(
            "prompt cannot be empty".into(),
        )));
    }
    Ok(())
}

/// `POST /v1/images/edits`.
pub async fn edit_images(
    State(state): State<AppState>,
    headers: HeaderMap,
    req: Request,
) -> Result<Response, ApiError> {
    let (parsed_body, api_key_id) = parse_and_authorize_image_request(
        &state,
        &headers,
        req,
        state.upstream_client(),
        state.config().server.request_max_body_bytes,
    )
    .await?;
    validate_image_edit_body(&parsed_body)?;

    let response = call_unary_executor!(execute_image_edit, state, parsed_body, api_key_id);

    Ok(Json(response).into_response())
}

/// `POST /v1/images/variations`.
pub async fn create_image_variation(
    State(state): State<AppState>,
    headers: HeaderMap,
    req: Request,
) -> Result<Response, ApiError> {
    let (parsed_body, api_key_id) = parse_and_authorize_image_request(
        &state,
        &headers,
        req,
        state.upstream_client(),
        state.config().server.request_max_body_bytes,
    )
    .await?;

    if !parsed_body
        .files
        .iter()
        .any(|f| (f.name == "image" || f.name == "image[]") && !f.bytes.is_empty())
    {
        return Err(ApiError(CoreError::Validation(
            "missing or empty 'image' in request body".into(),
        )));
    }

    let response = call_unary_executor!(execute_image_variation, state, parsed_body, api_key_id);

    Ok(Json(response).into_response())
}

fn json_value_to_form_string(v: &serde_json::Value) -> Option<String> {
    if let Some(s) = v.as_str() {
        Some(s.to_string())
    } else if let Some(n) = v.as_i64() {
        Some(n.to_string())
    } else if let Some(f) = v.as_f64() {
        Some(f.to_string())
    } else {
        v.as_bool().map(|b| b.to_string())
    }
}

async fn parse_image_json(
    state: &AppState,
    headers: &HeaderMap,
    json: serde_json::Value,
    upstream_client: &Arc<openproxy_adapters::UpstreamClient>,
) -> Result<
    (
        ParsedImageMultipartBody,
        Option<openproxy_types::ids::ApiKeyId>,
    ),
    ApiError,
> {
    let model_name = json
        .get("model")
        .and_then(|v| v.as_str())
        .filter(|m| !m.is_empty())
        .unwrap_or("dall-e-2")
        .to_string();

    // Authenticate and authorize the API key for `model_name` BEFORE fetching any
    // remote `http://`/`https://` image URLs so unauthorized keys cannot trigger
    // outbound downloads.
    let api_key_id =
        crate::middleware::auth::authenticate_and_authorize_model(state, headers, &model_name)
            .await?;

    const MAX_IMAGE_INPUTS: usize = 16;
    let mut files = Vec::new();
    let mut total_image_bytes: usize = 0;
    let mut form_fields = Vec::new();

    if let Some(map) = json.as_object() {
        for (k, v) in map {
            if k == "image" || k == "image[]" || k == "mask" {
                if let Some(s) = v.as_str() {
                    if files.len() >= MAX_IMAGE_INPUTS {
                        return Err(ApiError(CoreError::Validation(format!(
                            "too many image inputs (max {MAX_IMAGE_INPUTS})"
                        ))));
                    }
                    let resolved = resolve_image_input(s, k, upstream_client).await?;
                    total_image_bytes = total_image_bytes.saturating_add(resolved.bytes.len());
                    if total_image_bytes > IMAGE_FETCH_LIMIT_BYTES {
                        return Err(ApiError(CoreError::Validation(format!(
                            "total image payload exceeds limit of {IMAGE_FETCH_LIMIT_BYTES} bytes"
                        ))));
                    }
                    files.push(resolved);
                } else if (k == "image" || k == "image[]")
                    && let Some(arr) = v.as_array()
                {
                    if files.len().saturating_add(arr.len()) > MAX_IMAGE_INPUTS {
                        return Err(ApiError(CoreError::Validation(format!(
                            "too many image inputs (max {MAX_IMAGE_INPUTS})"
                        ))));
                    }
                    for item in arr {
                        if let Some(s) = item.as_str() {
                            let resolved =
                                resolve_image_input(s, "image[]", upstream_client).await?;
                            total_image_bytes =
                                total_image_bytes.saturating_add(resolved.bytes.len());
                            if total_image_bytes > IMAGE_FETCH_LIMIT_BYTES {
                                return Err(ApiError(CoreError::Validation(format!(
                                    "total image payload exceeds limit of {IMAGE_FETCH_LIMIT_BYTES} bytes"
                                ))));
                            }
                            files.push(resolved);
                        }
                    }
                }
            } else if let Some(val_str) = json_value_to_form_string(v) {
                form_fields.push((k.clone(), val_str));
            }
        }
    }

    Ok((
        ParsedImageMultipartBody {
            model_name,
            files,
            form_fields,
        },
        api_key_id,
    ))
}

async fn parse_and_authorize_image_request(
    state: &AppState,
    headers: &HeaderMap,
    req: Request,
    upstream_client: &Arc<openproxy_adapters::UpstreamClient>,
    body_limit: usize,
) -> Result<
    (
        ParsedImageMultipartBody,
        Option<openproxy_types::ids::ApiKeyId>,
    ),
    ApiError,
> {
    let is_multipart = req
        .headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.contains("multipart/form-data"));

    if is_multipart {
        let multipart = Multipart::from_request(req, &())
            .await
            .map_err(|e| ApiError(CoreError::Validation(format!("multipart extract: {e}"))))?;
        let parsed = parse_image_multipart(multipart).await?;
        let api_key_id = crate::middleware::auth::authenticate_and_authorize_model(
            state,
            headers,
            &parsed.model_name,
        )
        .await?;
        return Ok((parsed, api_key_id));
    }

    // Security (OP-14): the JSON body limit is the configured
    // `request_max_body_bytes` (it was a hardcoded 64 MiB — 2x the old global
    // 32 MiB ceiling — on an endpoint whose body is parsed before the model
    // is dispatched).
    let body_bytes = axum::body::to_bytes(req.into_body(), body_limit)
        .await
        .map_err(|e| ApiError(CoreError::Validation(format!("read body: {e}"))))?;

    let json: serde_json::Value = serde_json::from_slice(&body_bytes)
        .map_err(|e| ApiError(CoreError::Validation(format!("invalid json body: {e}"))))?;

    parse_image_json(state, headers, json, upstream_client).await
}

fn extension_for_mime(mime: &str) -> &'static str {
    match mime {
        "image/jpeg" | "image/jpg" => "jpg",
        "image/webp" => "webp",
        "image/gif" => "gif",
        _ => "png",
    }
}

fn sniff_image_mime(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        "image/jpeg"
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        "image/webp"
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        "image/gif"
    } else {
        "image/png"
    }
}

fn build_image_multipart_file(
    field_name: &str,
    content_type: &str,
    bytes: bytes::Bytes,
) -> MultipartFile {
    let base_name = field_name.trim_end_matches("[]");
    let ext = extension_for_mime(content_type);
    MultipartFile {
        name: field_name.to_string(),
        file_name: format!("{base_name}.{ext}"),
        content_type: content_type.to_string(),
        bytes,
    }
}

async fn fetch_remote_image(
    url: &str,
    upstream_client: &Arc<openproxy_adapters::UpstreamClient>,
) -> Result<bytes::Bytes, ApiError> {
    let uri: axum::http::Uri = url
        .parse()
        .map_err(|e| ApiError(CoreError::Validation(format!("invalid image URL: {e}"))))?;

    let scheme = uri.scheme_str();
    if scheme != Some("http") && scheme != Some("https") {
        return Err(ApiError(CoreError::Validation(
            "only HTTP and HTTPS schemes are allowed".into(),
        )));
    }

    let host = uri
        .host()
        .ok_or_else(|| ApiError(CoreError::Validation("image URL must have a host".into())))?;

    let port = uri.port_u16().unwrap_or_else(|| {
        if uri.scheme_str() == Some("https") {
            443
        } else {
            80
        }
    });

    if port != 80 && port != 443 {
        return Err(ApiError(CoreError::Validation(
            "non-standard ports are not allowed".into(),
        )));
    }

    let allow_private = cfg!(test)
        || std::env::var("OPENPROXY_ALLOW_PRIVATE_IMAGES").is_ok_and(|v| v == "true" || v == "1");

    if !allow_private {
        // SSRF guard for a user-supplied URL. `resolve_public_host` validates every
        // resolved address AND seeds the upstream client's shared DNS cache, so the
        // connector dials the addresses validated here instead of re-resolving
        // (which would reopen a DNS-rebinding window, notably when
        // `OPENPROXY_ALLOW_PRIVATE_UPSTREAMS` is set for provider upstreams).
        openproxy_adapters::upstream::resolve_public_host(host, port)
            .await
            .map_err(|e| {
                ApiError(CoreError::Validation(format!(
                    "image URL host rejected: {e}"
                )))
            })?;
    }

    let mut req = openproxy_adapters::UpstreamRequest::get(url);
    // Non-streaming: the response is a single bounded asset, not an SSE pipe.
    // This both applies the non-streaming body limit and opts out of the
    // TTFT-derived deadline quirks of the streaming path.
    req.is_streaming = false;
    let cancel = openproxy_adapters::CancellationToken::new();
    // Dedicated short profile (OP-01): the fetch used to run under
    // `TimeoutProfile::Chat`, whose 6 s TTFT accidentally capped the whole
    // download while leaving the byte count unbounded. Bind the fetch
    // explicitly instead: 10 s to first byte, 15 s max chunk gap, 60 s total.
    let profile =
        openproxy_adapters::TimeoutProfile::Custom(openproxy_adapters::ResolvedTimeouts {
            dns_ms: 5_000,
            dial_ms: 5_000,
            tls_ms: 5_000,
            write_ms: 5_000,
            headers_ms: 10_000,
            body_chunk_ms: 15_000,
            total_ms: 60_000,
        });
    let mut resp = upstream_client
        .call(req, profile, cancel)
        .await
        .map_err(|e| {
            ApiError(CoreError::UpstreamConnection(format!(
                "failed to fetch image URL: {e}"
            )))
        })?;

    // Security (OP-01): the origin's status was previously ignored — any 4xx/5xx
    // body was collected as if it were a valid image.
    if !resp.status.is_success() {
        return Err(ApiError(CoreError::UpstreamConnection(format!(
            "image URL returned HTTP {} (expected 2xx)",
            resp.status
        ))));
    }

    // Bounded collection (OP-01): abort as soon as the cap is exceeded instead
    // of accumulating the whole response in RAM.
    let mut buf = bytes::BytesMut::new();
    loop {
        let Some(chunk) = resp.body.next_chunk().await.map_err(|e| {
            ApiError(CoreError::UpstreamConnection(format!(
                "failed to read image URL body: {e}"
            )))
        })?
        else {
            break;
        };
        if buf.len() + chunk.len() > IMAGE_FETCH_LIMIT_BYTES {
            return Err(ApiError(CoreError::Validation(format!(
                "remote image exceeds the {} MiB fetch limit",
                IMAGE_FETCH_LIMIT_BYTES / (1024 * 1024)
            ))));
        }
        buf.extend_from_slice(&chunk);
        resp.body.note_content_chunk();
    }
    Ok(buf.freeze())
}

fn decode_base64_image(raw: &str) -> Result<(bytes::Bytes, String), ApiError> {
    use base64::Engine as _;
    let (explicit_mime, b64_clean) = if let Some(rest) = raw.strip_prefix("data:")
        && let Some((mime_part, b64_part)) = rest.split_once(";base64,")
    {
        let mime = mime_part.trim();
        let explicit = if mime.starts_with("image/") {
            Some(mime.to_ascii_lowercase())
        } else {
            None
        };
        (explicit, b64_part.trim())
    } else {
        (None, raw.trim())
    };
    let bytes: bytes::Bytes = base64::engine::general_purpose::STANDARD
        .decode(b64_clean)
        .map_err(|e| {
            ApiError(CoreError::Validation(format!(
                "invalid base64 image data: {e}"
            )))
        })?
        .into();
    let mime = explicit_mime.unwrap_or_else(|| sniff_image_mime(&bytes).to_string());
    Ok((bytes, mime))
}

async fn resolve_image_input(
    raw: &str,
    field_name: &str,
    upstream_client: &Arc<openproxy_adapters::UpstreamClient>,
) -> Result<MultipartFile, ApiError> {
    let trimmed = raw.trim();
    let (bytes, content_type) = if trimmed.starts_with("http://") || trimmed.starts_with("https://")
    {
        let b = fetch_remote_image(trimmed, upstream_client).await?;
        let mime = sniff_image_mime(&b).to_string();
        (b, mime)
    } else {
        decode_base64_image(trimmed)?
    };
    Ok(build_image_multipart_file(field_name, &content_type, bytes))
}

async fn process_multipart_field(
    field: axum::extract::multipart::Field<'_>,
    files: &mut Vec<MultipartFile>,
    form_fields: &mut Vec<(String, String)>,
    model_name: &mut String,
) {
    let name = field.name().unwrap_or("").to_string();
    let is_file =
        field.file_name().is_some() || name == "image" || name == "image[]" || name == "mask";
    if is_file && name != "model" {
        let file_name = field.file_name().unwrap_or("image.png").to_string();
        let content_type = field.content_type().unwrap_or("image/png").to_string();
        let bytes = field.bytes().await.unwrap_or_default();
        files.push(MultipartFile {
            name,
            file_name,
            content_type,
            bytes,
        });
    } else if name == "model" {
        *model_name = field.text().await.unwrap_or_default();
    } else {
        let value = field.text().await.unwrap_or_default();
        form_fields.push((name, value));
    }
}

async fn parse_image_multipart(
    mut multipart: Multipart,
) -> Result<ParsedImageMultipartBody, ApiError> {
    let mut model_name = String::new();
    let mut files = Vec::new();
    let mut form_fields = Vec::new();

    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError(CoreError::Validation(format!("multipart parse: {e}"))))?
    {
        process_multipart_field(field, &mut files, &mut form_fields, &mut model_name).await;
    }

    if model_name.is_empty() {
        model_name = form_fields
            .iter()
            .find(|(k, _)| k == "model")
            .map(|(_, v)| v.clone())
            .filter(|m| !m.is_empty())
            .unwrap_or_else(|| "dall-e-2".to_string());
    }

    Ok(ParsedImageMultipartBody {
        model_name,
        files,
        form_fields,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_base64_image_preserves_jpeg_and_webp_mime() {
        use base64::Engine as _;
        let payload = base64::engine::general_purpose::STANDARD.encode(b"dummy");

        let (bytes_jpg, mime_jpg) =
            decode_base64_image(&format!("data:image/jpeg;base64,{payload}")).expect("jpeg");
        assert_eq!(&bytes_jpg[..], b"dummy");
        assert_eq!(mime_jpg, "image/jpeg");
        let file_jpg = build_image_multipart_file("image", &mime_jpg, bytes_jpg);
        assert_eq!(file_jpg.file_name, "image.jpg");
        assert_eq!(file_jpg.content_type, "image/jpeg");

        let (bytes_webp, mime_webp) =
            decode_base64_image(&format!("data:image/webp;base64,{payload}")).expect("webp");
        assert_eq!(&bytes_webp[..], b"dummy");
        assert_eq!(mime_webp, "image/webp");
        let file_webp = build_image_multipart_file("image[]", &mime_webp, bytes_webp);
        assert_eq!(file_webp.name, "image[]");
        assert_eq!(file_webp.file_name, "image.webp");
        assert_eq!(file_webp.content_type, "image/webp");
    }

    #[test]
    fn validate_image_edit_body_accepts_image_array_field() {
        let body = ParsedImageMultipartBody {
            model_name: "gpt-image-1".into(),
            files: vec![MultipartFile {
                name: "image[]".into(),
                file_name: "image.png".into(),
                content_type: "image/png".into(),
                bytes: bytes::Bytes::from_static(b"pngdata"),
            }],
            form_fields: vec![("prompt".into(), "combine".into())],
        };
        assert!(validate_image_edit_body(&body).is_ok());
    }

    #[tokio::test]
    async fn parse_image_multipart_accepts_image_array_without_filename() {
        use axum::body::Body;
        use axum::http::Request;

        let boundary = "BOUNDARY123";
        let raw_body = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\ngpt-image-1\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"prompt\"\r\n\r\nadd sunglasses\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"image[]\"\r\n\r\nrawpngbytes\r\n--{boundary}--\r\n"
        );

        let req = Request::builder()
            .header(
                "content-type",
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(Body::from(raw_body))
            .unwrap();

        let multipart = Multipart::from_request(req, &()).await.unwrap();
        let parsed = parse_image_multipart(multipart).await.unwrap();

        assert_eq!(parsed.model_name, "gpt-image-1");
        assert_eq!(parsed.files.len(), 1);
        assert_eq!(parsed.files[0].name, "image[]");
        assert_eq!(parsed.files[0].file_name, "image.png");
        assert_eq!(&parsed.files[0].bytes[..], b"rawpngbytes");
        assert!(validate_image_edit_body(&parsed).is_ok());
    }
}
