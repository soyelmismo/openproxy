//! Header redaction helpers.
//!
//! `usage.request_headers` is operator-visible, so persisting
//! caller credentials verbatim would leak them. [`redact_sensitive_headers`]
//! and [`redact_btreemap_sensitive`] are the single source of truth for
//! what counts as sensitive; any path that ingests third-party headers
//! into a row must go through one of them.
//!
//! Sensitive keys (case-insensitive): `authorization` (Bearer tokens),
//! `x-api-key` (de-facto standard), `api-key` (Azure OpenAI),
//! `x-goog-api-key` (Gemini, `AdapterAuthType::GoogApiKey`),
//! `proxy-authorization` (RFC 7617 — would leak the caller's identity),
//! `cookie`, `set-cookie`, `x-auth-token` (Kiro, dashboard frameworks).
//! Everything else is forwarded verbatim. Adding an entry is a one-line
//! change to [`is_sensitive`]; the tests below pin the set.
//!
//! Call sites: `crates/openproxy-server/src/handlers/chat.rs` (header ingress)
//! and `pipeline::dispatch_upstream`. `UsageRecordBuilder` does not redact
//! because the handler is the only path that injects client headers.
use http::HeaderMap;
use std::collections::BTreeMap;

/// Return `true` if `name` (case-insensitive) is a known credential header.
pub fn is_sensitive(name: &str) -> bool {
    match name.len() {
        6 => name.eq_ignore_ascii_case("cookie") || name.eq_ignore_ascii_case("apikey"),
        7 => name.eq_ignore_ascii_case("api-key"),
        9 => name.eq_ignore_ascii_case("x-api-key"),
        10 => name.eq_ignore_ascii_case("set-cookie"),
        11 => name.eq_ignore_ascii_case("x-auth-sign"),
        12 => name.eq_ignore_ascii_case("x-auth-token"),
        13 => name.eq_ignore_ascii_case("authorization"),
        14 => name.eq_ignore_ascii_case("x-goog-api-key"),
        15 => name.eq_ignore_ascii_case("x-authorization"),
        19 => name.eq_ignore_ascii_case("proxy-authorization"),
        _ => false,
    }
}

/// The literal value substituted in for any redacted header.
pub const REDACTED_PLACEHOLDER: &str = "[REDACTED]";

/// Project a `HeaderMap` into a `BTreeMap<String, String>` with
/// all secret-bearing header values replaced by
/// [`REDACTED_PLACEHOLDER`].
///
/// Non-ASCII values become `""` (matching the legacy
/// `v.to_str().unwrap_or("")` behavior used at the only
/// historical call site).
///
/// ## Example
///
/// ```ignore
/// use axum::http::HeaderMap;
/// let mut headers = HeaderMap::new();
/// headers.insert("authorization", "Bearer sk-secret".parse().unwrap());
/// headers.insert("content-type", "application/json".parse().unwrap());
/// let out = redact_sensitive_headers(&headers);
/// assert_eq!(out.get("authorization").unwrap(), "[REDACTED]");
/// assert_eq!(out.get("content-type").unwrap(), "application/json");
/// ```
/// Maximum length, in bytes, of a single header value after redaction.
/// The 32 MiB body limit does not bound `HeaderMap` (it is parsed before
/// the body extractor runs), so without a cap a megabyte `User-Agent`
/// inflates `usage.request_headers` past what the admin UI can render.
/// 4 KiB exceeds any legitimate header (longest RFC `User-Agent`: 1 KiB).
pub const REDACTED_HEADER_VALUE_MAX: usize = 4 * 1024;

/// Truncate a header value to [`REDACTED_HEADER_VALUE_MAX`] bytes plus an
/// ellipsis marker, so the dashboard can see the value was cut off.
fn truncate_header_value(v: &str) -> std::borrow::Cow<'_, str> {
    if v.len() <= REDACTED_HEADER_VALUE_MAX {
        std::borrow::Cow::Borrowed(v)
    } else {
        // `char_indices` is byte-accurate; cutting at a non-char
        // boundary would panic on the next `.to_string()`.
        let cut = v
            .char_indices()
            .take_while(|(i, _)| *i < REDACTED_HEADER_VALUE_MAX)
            .last()
            .map_or(0, |(i, c)| i + c.len_utf8());
        let mut s = String::with_capacity(cut + "...[truncated]".len());
        s.push_str(v.get(..cut).unwrap_or(v));
        s.push_str("...[truncated]");
        std::borrow::Cow::Owned(s)
    }
}

/// Project a `HeaderMap` into a `BTreeMap<String, String>`, replacing
/// secret-bearing values with [`REDACTED_PLACEHOLDER`] and capping the rest
/// at [`REDACTED_HEADER_VALUE_MAX`]. Non-ASCII values become `""`, matching
/// the legacy `v.to_str().unwrap_or("")` behaviour of the original call site.
pub fn redact_sensitive_headers(headers: &HeaderMap) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for k in headers.keys() {
        let key_str = k.as_str();
        let value = if is_sensitive(key_str) {
            REDACTED_PLACEHOLDER.to_string()
        } else if let Some(v) = headers.get_all(k).iter().next_back() {
            // `to_str()` errs on non-ASCII; legacy behaviour dropped those
            // silently (empty string) — keep it, plus the value cap.
            truncate_header_value(v.to_str().unwrap_or("")).into_owned()
        } else {
            String::new()
        };
        out.insert(key_str.to_string(), value);
    }
    out
}

/// BTreeMap-input variant of [`redact_sensitive_headers`] for
/// `pipeline::dispatch_upstream`, which already holds a `BTreeMap` by the
/// time it persists — a `HeaderMap` round-trip would only re-lowercase keys.
/// Keys are never deleted: the dashboard must show WHICH headers were sent.
pub fn redact_btreemap_sensitive(
    mut headers: BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    for (k, v) in &mut headers {
        if is_sensitive(k) {
            v.clear();
            v.push_str(REDACTED_PLACEHOLDER);
        } else if v.len() > REDACTED_HEADER_VALUE_MAX {
            let truncated = truncate_header_value(v).into_owned();
            *v = truncated;
        }
    }
    headers
}

#[cfg(test)]
#[path = "../tests/unit/redact.rs"]
mod tests;
