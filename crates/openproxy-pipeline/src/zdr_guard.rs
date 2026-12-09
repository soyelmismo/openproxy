//! RAII zeroization guards and ZDR-aware JSON patching helpers for `openproxy-pipeline`.
//!
//! Dropping any guard with `zdr == true` wipes its owned payload even when an
//! async function returns early via `?` or its future is cancelled mid-`.await`.

use std::borrow::Cow;
use std::ops::{Deref, DerefMut};

use bytes::BufMut as _;
use openproxy_adapters::upstream::UpstreamRequest;
use openproxy_types::OpenAIResponse;
use openproxy_types::error::CoreError;

/// RAII guard that zeroizes a `bytes::Bytes` buffer on `Drop` when uniquely owned and `zdr == true`.
pub(crate) struct ZdrBytesGuard {
    bytes: Option<bytes::Bytes>,
    zdr: bool,
}

impl ZdrBytesGuard {
    pub(crate) fn new(bytes: bytes::Bytes, zdr: bool) -> Self {
        Self {
            bytes: Some(bytes),
            zdr,
        }
    }

    pub(crate) fn as_bytes(&self) -> &[u8] {
        self.bytes.as_deref().unwrap_or(&[])
    }

    pub(crate) fn len(&self) -> usize {
        self.as_bytes().len()
    }

    pub(crate) fn clone_bytes(&self) -> bytes::Bytes {
        self.bytes.clone().unwrap_or_default()
    }

    /// Disarms the guard and returns the owned `Bytes`.
    pub(crate) fn take(mut self) -> bytes::Bytes {
        self.bytes.take().unwrap_or_default()
    }
}

impl Drop for ZdrBytesGuard {
    fn drop(&mut self) {
        if self.zdr
            && let Some(ref mut b) = self.bytes
        {
            let _ = openproxy_types::zdr::zeroize_bytes_if_unique(b);
        }
    }
}

/// RAII guard for `UpstreamRequest` that zeroizes `body` on early return/drop before dispatch.
pub(crate) struct ZdrUpstreamRequestGuard {
    req: Option<UpstreamRequest>,
    zdr: bool,
}

impl ZdrUpstreamRequestGuard {
    pub(crate) fn new(req: UpstreamRequest, zdr: bool) -> Self {
        Self {
            req: Some(req),
            zdr,
        }
    }

    pub(crate) fn as_ref(&self) -> Option<&UpstreamRequest> {
        self.req.as_ref()
    }

    /// Returns a `ZdrBytesGuard` holding a ref-counted handle to `req.body` so that
    /// once the inner `upstream_client.call(req.take(), ...)` future completes or is
    /// cancelled (dropping its handle first), this guard becomes the unique owner and
    /// zeroizes the underlying buffer.
    pub(crate) fn body_guard(&self) -> Option<ZdrBytesGuard> {
        if !self.zdr {
            return None;
        }
        self.req
            .as_ref()
            .and_then(|r| r.body.as_ref())
            .map(|b| ZdrBytesGuard::new(b.clone(), true))
    }

    pub(crate) fn take(mut self) -> Option<UpstreamRequest> {
        self.req.take()
    }
}

impl Drop for ZdrUpstreamRequestGuard {
    fn drop(&mut self) {
        if self.zdr
            && let Some(ref mut req) = self.req
            && let Some(ref mut body) = req.body
        {
            let _ = openproxy_types::zdr::zeroize_bytes_if_unique(body);
        }
    }
}

/// RAII guard that zeroizes a `serde_json::Value` on `Drop` when `zdr == true`.
pub(crate) struct ZdrJsonGuard {
    val: Option<serde_json::Value>,
    zdr: bool,
}

impl ZdrJsonGuard {
    pub(crate) fn new(val: serde_json::Value, zdr: bool) -> Self {
        Self {
            val: Some(val),
            zdr,
        }
    }

    pub(crate) fn as_ref(&self) -> Option<&serde_json::Value> {
        self.val.as_ref()
    }

    pub(crate) fn take(mut self) -> serde_json::Value {
        self.val.take().unwrap_or(serde_json::Value::Null)
    }
}

impl Drop for ZdrJsonGuard {
    fn drop(&mut self) {
        if self.zdr
            && let Some(ref mut v) = self.val
        {
            openproxy_types::zdr::zeroize_json_value(v);
        }
    }
}

/// RAII guard that zeroizes a `String` on `Drop` when `zdr == true`.
pub(crate) struct ZdrStringGuard {
    val: Option<String>,
    zdr: bool,
}

impl ZdrStringGuard {
    pub(crate) fn new(val: String, zdr: bool) -> Self {
        Self {
            val: Some(val),
            zdr,
        }
    }

    pub(crate) fn as_str(&self) -> &str {
        self.val.as_deref().unwrap_or("")
    }

    pub(crate) fn take(mut self) -> String {
        self.val.take().unwrap_or_default()
    }
}

impl Drop for ZdrStringGuard {
    fn drop(&mut self) {
        if self.zdr
            && let Some(ref mut s) = self.val
        {
            openproxy_types::zdr::zeroize_string(s);
        }
    }
}

/// RAII guard that zeroizes an owned `Cow<'a, str>` on `Drop` when `zdr == true`.
pub(crate) struct ZdrCowStrGuard<'a> {
    val: Cow<'a, str>,
    zdr: bool,
}

impl<'a> ZdrCowStrGuard<'a> {
    pub(crate) fn new(val: Cow<'a, str>, zdr: bool) -> Self {
        Self { val, zdr }
    }

    pub(crate) fn as_str(&self) -> &str {
        self.val.as_ref()
    }
}

impl Drop for ZdrCowStrGuard<'_> {
    fn drop(&mut self) {
        if self.zdr
            && let Cow::Owned(ref mut s) = self.val
        {
            openproxy_types::zdr::zeroize_string(s);
        }
    }
}

/// RAII guard that zeroizes an `OpenAIResponse` on `Drop` when `zdr == true`.
pub(crate) struct ZdrOpenAIResponseGuard {
    resp: Option<OpenAIResponse>,
    zdr: bool,
}

impl ZdrOpenAIResponseGuard {
    pub(crate) fn new(resp: OpenAIResponse, zdr: bool) -> Self {
        Self {
            resp: Some(resp),
            zdr,
        }
    }

    pub(crate) fn as_ref(&self) -> Option<&OpenAIResponse> {
        self.resp.as_ref()
    }

    pub(crate) fn as_mut(&mut self) -> Option<&mut OpenAIResponse> {
        self.resp.as_mut()
    }

    pub(crate) fn take(mut self) -> Option<OpenAIResponse> {
        self.resp.take()
    }
}

impl Drop for ZdrOpenAIResponseGuard {
    fn drop(&mut self) {
        if self.zdr
            && let Some(ref mut r) = self.resp
        {
            openproxy_types::zdr::zeroize_openai_response(r);
        }
    }
}

/// RAII guard that zeroizes keys and values of a `Vec<(String, String)>` header list on `Drop`.
pub(crate) struct ZdrHeadersGuard {
    headers: Vec<(String, String)>,
    zdr: bool,
}

impl ZdrHeadersGuard {
    pub(crate) fn new(headers: Vec<(String, String)>, zdr: bool) -> Self {
        Self { headers, zdr }
    }
}

impl Deref for ZdrHeadersGuard {
    type Target = Vec<(String, String)>;

    fn deref(&self) -> &Self::Target {
        &self.headers
    }
}

impl DerefMut for ZdrHeadersGuard {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.headers
    }
}

impl Drop for ZdrHeadersGuard {
    fn drop(&mut self) {
        if self.zdr {
            for (k, v) in &mut self.headers {
                openproxy_types::zdr::zeroize_string(k);
                openproxy_types::zdr::zeroize_string(v);
            }
            self.headers.clear();
        }
    }
}

/// ZDR-aware equivalent of `openproxy_adapters::adapters::traits::patch_json_request_body`.
///
/// When `zdr == true`, zeroizes both the temporary parsed `serde_json::Value` and
/// the replaced input `Bytes` buffer (if uniquely owned), including on error paths.
pub(crate) fn patch_json_request_body_zdr<F>(
    body: bytes::Bytes,
    zdr: bool,
    patcher: F,
) -> Result<bytes::Bytes, CoreError>
where
    F: FnOnce(&mut serde_json::Map<String, serde_json::Value>),
{
    if body.is_empty() {
        return Ok(body);
    }
    let body_guard = ZdrBytesGuard::new(body, zdr);
    let val: serde_json::Value = serde_json::from_slice(body_guard.as_bytes())
        .map_err(|e| CoreError::Parse(e.to_string()))?;
    let mut val_guard = ZdrJsonGuard::new(val, zdr);

    let changed = val_guard
        .val
        .as_mut()
        .and_then(serde_json::Value::as_object_mut)
        .is_some_and(|obj| {
            patcher(obj);
            true
        });
    if !changed {
        return Ok(body_guard.take());
    }

    let mut writer = bytes::BytesMut::with_capacity(body_guard.len().saturating_add(64)).writer();
    if let Some(val_ref) = val_guard.as_ref()
        && let Err(e) = serde_json::to_writer(&mut writer, val_ref)
    {
        if zdr {
            let mut inner = writer.into_inner();
            openproxy_types::zdr::zeroize_bytes_mut(&mut inner);
        }
        return Err(CoreError::Parse(e.to_string()));
    }
    // Both `val_guard` and `body_guard` drop here and zeroize under ZDR.
    Ok(writer.into_inner().freeze())
}

/// Maps an `UpstreamError` to a static category label without exposing raw error details.
pub(crate) fn sanitize_upstream_error_kind(
    err: &openproxy_adapters::upstream::UpstreamError,
) -> &'static str {
    use openproxy_adapters::upstream::UpstreamError;
    match err {
        UpstreamError::Timeout(_) => "timeout",
        UpstreamError::Connection(_) => "connection",
        UpstreamError::Tls(_) => "tls",
        UpstreamError::Cancel => "cancel",
        UpstreamError::Http(_) => "http",
        UpstreamError::Decode(_) => "decode",
        UpstreamError::Invalid(_) => "invalid",
        _ => "other",
    }
}

#[cfg(test)]
#[path = "../tests/unit/zdr_wave3a_tests.rs"]
mod tests;
