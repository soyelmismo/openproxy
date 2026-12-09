//! Multipart form-data payload builder and upstream dispatch for unary endpoints.

use std::sync::Arc;

use bytes::Bytes;
use openproxy_adapters::adapters::ProviderAdapterEnum;
use openproxy_adapters::upstream::{
    CancellationToken, TimeoutProfile, UpstreamClient, UpstreamRequest, UpstreamResponse,
};
use openproxy_types::{CoreError, Result};

use super::apply_adapter_headers;

/// Strip characters that could inject headers or break quoted-string syntax in
/// `Content-Disposition` / `Content-Type` multipart part headers.
pub fn sanitize_header_token(raw: &str, fallback: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|&c| c != '\r' && c != '\n' && c != '"' && c != '\\' && !c.is_control())
        .collect();
    if cleaned.is_empty() {
        fallback.to_string()
    } else {
        cleaned
    }
}

/// File part descriptor for [`call_unary_multipart_upstream`].
pub struct MultipartFilePart<'a> {
    pub field_name: &'a str,
    pub file_name: &'a str,
    pub content_type: &'a str,
    pub bytes: &'a [u8],
}

/// Form fields and file parts for [`call_unary_multipart_upstream`].
pub struct MultipartUpstreamPayload<'a> {
    pub form_fields: &'a [(String, String)],
    pub files: &'a [MultipartFilePart<'a>],
    pub inject_model_field: bool,
}

/// Build a `multipart/form-data` body in a single pre-sized buffer (`len == capacity`).
pub fn build_multipart_body(
    boundary: &str,
    upstream_model_id: &str,
    payload: MultipartUpstreamPayload<'_>,
) -> Vec<u8> {
    let MultipartUpstreamPayload {
        form_fields,
        files,
        inject_model_field,
    } = payload;
    let b_bytes = boundary.as_bytes();
    let needs_model = inject_model_field || !form_fields.iter().any(|(k, _)| k == "model");
    let safe_model = needs_model.then(|| sanitize_header_token(upstream_model_id, "model"));

    let mut sanitized_fields: Vec<(String, &str)> = Vec::with_capacity(form_fields.len());
    for (name, val) in form_fields {
        if inject_model_field && name == "model" {
            continue;
        }
        sanitized_fields.push((sanitize_header_token(name, "field"), val.as_str()));
    }

    let mut sanitized_files: Vec<(String, String, String, &[u8])> = Vec::with_capacity(files.len());
    for file in files {
        sanitized_files.push((
            sanitize_header_token(file.field_name, "file"),
            sanitize_header_token(file.file_name, "upload.bin"),
            sanitize_header_token(file.content_type, "application/octet-stream"),
            file.bytes,
        ));
    }

    const PART_BOUNDARY_PREFIX: &[u8] = b"--";
    const PART_CRLF: &[u8] = b"\r\n";
    const PART_END: &[u8] = b"--\r\n";
    const PART_MODEL_HDR: &[u8] = b"\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n";
    const PART_FIELD_PREFIX: &[u8] = b"\r\nContent-Disposition: form-data; name=\"";
    const PART_FIELD_MID: &[u8] = b"\"\r\n\r\n";
    const PART_FILE_FILENAME: &[u8] = b"\"; filename=\"";
    const PART_FILE_CT: &[u8] = b"\"\r\nContent-Type: ";
    const PART_HDR_END: &[u8] = b"\r\n\r\n";

    let mut exact_len = PART_BOUNDARY_PREFIX.len() + b_bytes.len() + PART_END.len();
    if let Some(ref m) = safe_model {
        exact_len += PART_BOUNDARY_PREFIX.len()
            + b_bytes.len()
            + PART_MODEL_HDR.len()
            + m.len()
            + PART_CRLF.len();
    }
    for (safe_name, val) in &sanitized_fields {
        exact_len += PART_BOUNDARY_PREFIX.len()
            + b_bytes.len()
            + PART_FIELD_PREFIX.len()
            + safe_name.len()
            + PART_FIELD_MID.len()
            + val.len()
            + PART_CRLF.len();
    }
    for (safe_field, safe_filename, safe_ct, bytes) in &sanitized_files {
        exact_len += PART_BOUNDARY_PREFIX.len()
            + b_bytes.len()
            + PART_FIELD_PREFIX.len()
            + safe_field.len()
            + PART_FILE_FILENAME.len()
            + safe_filename.len()
            + PART_FILE_CT.len()
            + safe_ct.len()
            + PART_HDR_END.len()
            + bytes.len()
            + PART_CRLF.len();
    }

    let mut body = Vec::with_capacity(exact_len);
    if let Some(ref m) = safe_model {
        body.extend_from_slice(PART_BOUNDARY_PREFIX);
        body.extend_from_slice(b_bytes);
        body.extend_from_slice(PART_MODEL_HDR);
        body.extend_from_slice(m.as_bytes());
        body.extend_from_slice(PART_CRLF);
    }
    for (safe_name, val) in &sanitized_fields {
        body.extend_from_slice(PART_BOUNDARY_PREFIX);
        body.extend_from_slice(b_bytes);
        body.extend_from_slice(PART_FIELD_PREFIX);
        body.extend_from_slice(safe_name.as_bytes());
        body.extend_from_slice(PART_FIELD_MID);
        body.extend_from_slice(val.as_bytes());
        body.extend_from_slice(PART_CRLF);
    }
    for (safe_field, safe_filename, safe_ct, bytes) in &sanitized_files {
        body.extend_from_slice(PART_BOUNDARY_PREFIX);
        body.extend_from_slice(b_bytes);
        body.extend_from_slice(PART_FIELD_PREFIX);
        body.extend_from_slice(safe_field.as_bytes());
        body.extend_from_slice(PART_FILE_FILENAME);
        body.extend_from_slice(safe_filename.as_bytes());
        body.extend_from_slice(PART_FILE_CT);
        body.extend_from_slice(safe_ct.as_bytes());
        body.extend_from_slice(PART_HDR_END);
        body.extend_from_slice(bytes);
        body.extend_from_slice(PART_CRLF);
    }
    body.extend_from_slice(PART_BOUNDARY_PREFIX);
    body.extend_from_slice(b_bytes);
    body.extend_from_slice(PART_END);
    body
}

/// Build and send a `multipart/form-data` upstream request shared by audio and
/// image edit/variation endpoints.
pub async fn call_unary_multipart_upstream(
    upstream_client: &Arc<UpstreamClient>,
    adapter: &ProviderAdapterEnum,
    upstream_url: &str,
    api_key: &str,
    upstream_model_id: &str,
    payload: MultipartUpstreamPayload<'_>,
    zdr: bool,
) -> Result<UpstreamResponse> {
    let boundary = format!("----OpenProxyFormBoundary{}", uuid::Uuid::new_v4().simple());
    let body_bytes = Bytes::from(build_multipart_body(&boundary, upstream_model_id, payload));
    let _body_guard = super::ZeroizeGuard::new(body_bytes.clone(), zdr, super::zeroize_bytes);

    let mut upstream_req = UpstreamRequest::post_json(upstream_url, body_bytes);
    apply_adapter_headers(&mut upstream_req, adapter, api_key, upstream_model_id, true);
    let content_type = format!("multipart/form-data; boundary={boundary}");
    if let Ok(hv) = axum::http::HeaderValue::from_str(&content_type) {
        upstream_req
            .headers
            .insert(axum::http::header::CONTENT_TYPE, hv);
    }
    let cancel = CancellationToken::new();
    upstream_client
        .call(upstream_req, TimeoutProfile::Quota, cancel)
        .await
        .map_err(|e| CoreError::UpstreamConnection(format!("{upstream_url}: {e:?}")))
}
