//! HTTP transport compression middleware.
//!
//! Provides automated gzip compression for static dashboard
//! assets (`/admin/dist/*`, styles, fonts) and JSON API endpoints (`/v1/models`,
//! `/admin/api/*`).
//!
//! Strictly bypasses Server-Sent Events (`text/event-stream`) to preserve zero-latency
//! chunk-to-chunk streaming for LLM completions.

use axum::http::{HeaderMap, Response, header};
use http_body::Body;
use tower_http::compression::CompressionLayer;
use tower_http::compression::predicate::Predicate;

/// Minimum response body size in bytes before applying transport compression.
const MIN_COMPRESS_BYTES: u64 = 1024;

const COMPRESSIBLE_MIMES: &[&str] = &[
    "application/json",
    "text/json",
    "text/html",
    "text/css",
    "text/javascript",
    "application/javascript",
    "application/x-javascript",
    "text/plain",
    "text/markdown",
    "image/svg+xml",
    "application/wasm",
];

/// Custom compression predicate enforcing strict bypass for `text/event-stream`
/// and small responses (< 1 KiB) while compressing JSON, HTML, CSS, JS, SVG,
/// and font assets without allocating.
#[derive(Clone, Copy, Debug, Default)]
pub struct TransportCompressionPredicate;

impl TransportCompressionPredicate {
    #[inline]
    fn is_compressible_mime(base_type: &str) -> bool {
        let bytes = base_type.as_bytes();
        if bytes.len() >= 5 && bytes[bytes.len() - 5..].eq_ignore_ascii_case(b"+json") {
            return true;
        }
        if bytes.len() >= 5 && bytes[..5].eq_ignore_ascii_case(b"font/") {
            return true;
        }
        if bytes.len() >= 17 && bytes[..17].eq_ignore_ascii_case(b"application/font-") {
            return true;
        }
        COMPRESSIBLE_MIMES
            .iter()
            .any(|m| base_type.eq_ignore_ascii_case(m))
    }

    #[inline]
    fn should_compress_headers(headers: &HeaderMap) -> bool {
        // Do not double-compress if already encoded
        if headers.contains_key(header::CONTENT_ENCODING) {
            return false;
        }

        // Skip tiny responses where gzip header/CPU overhead outweighs savings.
        if let Some(len) = headers
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok())
            && len < MIN_COMPRESS_BYTES
        {
            return false;
        }

        let Some(content_type) = headers
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
        else {
            // If Content-Type is absent, do not compress by default
            return false;
        };

        let base_type = content_type
            .split(';')
            .next()
            .unwrap_or(content_type)
            .trim();

        // STRICT BYPASS: Server-Sent Events (SSE) must never be buffered/compressed
        if base_type.eq_ignore_ascii_case("text/event-stream") {
            return false;
        }

        Self::is_compressible_mime(base_type)
    }
}

impl Predicate for TransportCompressionPredicate {
    fn should_compress<B>(&self, response: &Response<B>) -> bool
    where
        B: Body,
    {
        if response
            .body()
            .size_hint()
            .upper()
            .is_some_and(|upper| upper < MIN_COMPRESS_BYTES)
        {
            return false;
        }
        Self::should_compress_headers(response.headers())
    }
}

/// Creates a [`CompressionLayer`] configured with [`TransportCompressionPredicate`].
pub fn transport_compression_layer() -> CompressionLayer<TransportCompressionPredicate> {
    CompressionLayer::new()
        .quality(tower_http::CompressionLevel::Fastest)
        .compress_when(TransportCompressionPredicate)
}

#[cfg(test)]
#[path = "../../tests/unit/middleware__compression.rs"]
mod tests;
