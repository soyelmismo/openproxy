//! h2c downgrade middleware for JetBrains Runtime 25 clients (JBR25).
//!
//! JetBrains IDEs (IntelliJ, PyCharm, WebStorm, AI Assistant) speak HTTP/2
//! cleartext and open plain-HTTP connections with an RFC 7540 §3.2 upgrade
//! preamble: `Upgrade: h2c` + `HTTP2-Settings` + `Connection` carrying both
//! tokens. A server that neither answers `101 Switching Protocols` nor strips
//! the upgrade hop-by-hop headers leaves the JBR client in a broken state —
//! the request stalls or dies instead of falling back to HTTP/1.1.
//!
//! We never speak h2c ourselves. The fix is the documented fallback path:
//! detect the preamble, strip the upgrade hop-by-hop headers, and force
//! `connection: close` so the exchange completes as plain HTTP/1.1 and the
//! client reconnects per request. Behavior mirrors 9router's custom-server
//! downgrade (parity source: quangdang46/openproxy `src/core/h2c.rs`, MIT).
//!
//! Scope guard: only the literal `h2c` token is touched. WebSocket handshakes
//! (`Upgrade: websocket`) and every other upgrade target pass through
//! untouched, so `/admin/ws` live logs keep working.

use axum::{extract::Request, middleware::Next, response::Response};

/// True when an `Upgrade` header value requests `h2c` (case-insensitive,
/// trimmed). JBR25 sends exactly one token; a comma list is still honored by
/// comparing each token.
pub fn is_h2c_upgrade(upgrade_headers: &[&str]) -> bool {
    upgrade_headers
        .iter()
        .flat_map(|value| value.split(','))
        .any(|token| token.trim().eq_ignore_ascii_case("h2c"))
}

/// Drop `upgrade` and `http2-settings` tokens from a `Connection` list.
///
/// Returns `None` when nothing remains (the header must be deleted); the
/// fallback always appends `close` — the RFC 7540 §3.2 downgrade contract is
/// that the exchange finishes on this response and the client reconnects, so
/// a lingering keep-alive on a half-upgraded connection is never offered.
pub fn cleaned_connection_tokens(value: &str) -> Option<String> {
    let kept: Vec<&str> = value
        .split(',')
        .map(str::trim)
        .filter(|token| {
            !token.is_empty()
                && !token.eq_ignore_ascii_case("upgrade")
                && !token.eq_ignore_ascii_case("http2-settings")
        })
        .collect();
    if kept.iter().any(|token| token.eq_ignore_ascii_case("close")) {
        return Some("close".to_string());
    }
    Some(if kept.is_empty() {
        "close".to_string()
    } else {
        format!("{}, close", kept.join(", "))
    })
}

/// Axum middleware fn: see module docs.
pub async fn h2c_downgrade(mut req: Request, next: Next) -> Response {
    let is_h2c = req
        .headers()
        .get_all(axum::http::header::UPGRADE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|token| token.trim().eq_ignore_ascii_case("h2c"));

    if is_h2c {
        let headers = req.headers_mut();
        headers.remove(axum::http::header::UPGRADE);
        headers.remove("http2-settings");
        match headers
            .get(axum::http::header::CONNECTION)
            .and_then(|v| v.to_str().ok())
        {
            Some(value) => {
                if let Some(cleaned) = cleaned_connection_tokens(value)
                    && let Ok(header_value) = axum::http::HeaderValue::from_str(&cleaned)
                {
                    headers.insert(axum::http::header::CONNECTION, header_value);
                }
            }
            None => {
                headers.insert(
                    axum::http::header::CONNECTION,
                    axum::http::HeaderValue::from_static("close"),
                );
            }
        }
    }

    next.run(req).await
}

#[cfg(test)]
#[path = "../../tests/unit/middleware__h2c.rs"]
mod tests;
