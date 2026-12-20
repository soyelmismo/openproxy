//! Browser security headers (CSP, `X-Frame-Options`, `nosniff`).
//!
//! Applied on the outermost layer so every response — public API, admin
//! API, SPA shell and static assets — carries the same policy.
//!
//! ## Content-Security-Policy rationale
//!
//! The dashboard renders LLM output through `unsafeHTML` (Markdown/LaTeX).
//! The renderer escapes everything (see `web/src/static/src/lib/markdown.ts`),
//! but CSP is the second line of defence if a future regression lets
//! markup through:
//!
//! * `script-src 'self'` — explicit (not just inherited from `default-src`)
//!   so inline handlers (`onerror=`) and `javascript:` never execute.
//! * `style-src-elem 'self'` — an injected `<style>` element is inert, which
//!   closes the CSS-only clickjacking/redressing vector. The SPA bundles
//!   every stylesheet (including uPlot's) into `/admin/dist/app.css`.
//! * `style-src-attr 'unsafe-inline'` — lit-html templates use hundreds of
//!   `style="…"` attributes; an attribute cannot load external resources or
//!   overlay other elements the way a `<style>` block can, so this stays
//!   allowed. `style-src` keeps `'unsafe-inline'` only as the fallback for
//!   browsers without `-elem`/`-attr` support.
//! * `connect-src 'self' ws://<host> wss://<host>` — the live-logs socket
//!   is same-origin. Listing the scheme+host explicitly (instead of bare
//!   `ws:`/`wss:`) means injected script could not exfiltrate to an
//!   attacker-controlled WebSocket endpoint. `<host>` is the request's
//!   `Host` header, validated to a conservative character set.
//! * `img-src` lists the two favicon fallbacks the provider cards use;
//!   Google's `s2/favicons` answers with a redirect to `*.gstatic.com`, so
//!   that host must be allowed too or the fallback never renders.
//! * `object-src 'none'`, `base-uri 'self'`, `frame-ancestors 'none'` —
//!   standard hardening; `frame-ancestors` mirrors `X-Frame-Options: DENY`.

use axum::{
    extract::{Request, State},
    http::{HeaderValue, header},
    middleware::Next,
    response::Response,
};

use crate::state::AppState;

/// Policy directives that do not depend on the request.
/// Strict admin SPA CSP: no `'unsafe-eval'`, no third-party script CDNs, and
/// no inline `<style>` elements. The Z.ai / AutoClaw Aliyun Captcha SDK is
/// isolated on `/admin/zai-captcha.html` inside a sandboxed opaque-origin iframe.
const CSP_STATIC_PREFIX_FRAME_DENY: &str = "default-src 'self'; \
script-src 'self'; \
object-src 'none'; \
base-uri 'self'; \
frame-src 'self'; \
frame-ancestors 'none'; \
img-src 'self' data: blob: https://www.google.com https://*.gstatic.com https://icons.duckduckgo.com; \
style-src 'self' 'unsafe-inline'; \
style-src-elem 'self'; \
style-src-attr 'unsafe-inline'; \
media-src 'self' blob:";

/// Policy directives for embedded same-origin framing (used exclusively by `/admin/panel`).
const CSP_STATIC_PREFIX_FRAME_SELF: &str = "default-src 'self'; \
script-src 'self'; \
object-src 'none'; \
base-uri 'self'; \
frame-src 'self'; \
frame-ancestors 'self'; \
img-src 'self' data: blob: https://www.google.com https://*.gstatic.com https://icons.duckduckgo.com; \
style-src 'self' 'unsafe-inline'; \
style-src-elem 'self'; \
style-src-attr 'unsafe-inline'; \
media-src 'self' blob:";

/// Strict CSP for the PUBLIC money surface (`/checkout`, `/checkout.js`,
/// `/terms`, `/v1/*`). Root fix for the CSP over-exposure (audit A5-03): the
/// dashboard needs `'unsafe-eval'` and alicdn/alibaba origins for its chart
/// providers, but that wide policy used to ride on the checkout page too —
/// the one surface an anonymous buyer loads with a paid capability in it.
/// The checkout loads exclusively same-origin assets (theme-init.js,
/// app.css, checkout.js — verified), so everything else is denied and a
/// hypothetical future markup regression in the QR/plan rendering cannot
/// load attacker-controlled scripts or exfiltrate anywhere.
const CSP_PUBLIC_MONEY_SURFACE: &str = "default-src 'self'; \
script-src 'self'; \
object-src 'none'; \
base-uri 'self'; \
frame-ancestors 'none'; \
img-src 'self' data:; \
style-src 'self' 'unsafe-inline'; \
style-src-elem 'self'; \
style-src-attr 'unsafe-inline'; \
connect-src 'self'; \
media-src 'self' blob:";

/// Accept only `host[:port]` made of characters that are valid in a CSP
/// host-source. Anything else (spaces, `;`, quotes, …) is dropped so a
/// hostile `Host` header cannot inject directives.
fn sanitized_host(req: &Request) -> Option<&str> {
    let host = req.headers().get(header::HOST)?.to_str().ok()?.trim();
    let ok = !host.is_empty()
        && host.len() <= 253
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']'));
    ok.then_some(host)
}

/// Build the full CSP string for a request.
pub(crate) fn build_csp(host: Option<&str>) -> String {
    build_csp_internal(host, false)
}

/// Build the full CSP string with same-origin frame ancestors allowed (`frame-ancestors 'self'`).
pub(crate) fn build_csp_with_frame_ancestors_self(host: Option<&str>) -> String {
    build_csp_internal(host, true)
}

fn build_csp_internal(host: Option<&str>, allow_same_origin_framing: bool) -> String {
    let prefix = if allow_same_origin_framing {
        CSP_STATIC_PREFIX_FRAME_SELF
    } else {
        CSP_STATIC_PREFIX_FRAME_DENY
    };
    match host {
        Some(h) => format!("{prefix}; connect-src 'self' ws://{h} wss://{h};"),
        None => format!("{prefix}; connect-src 'self';"),
    }
}

/// Route-scoped CSP exclusively for `/admin/zai-captcha.html`, which runs
/// inside `<iframe sandbox="allow-scripts">` (opaque origin) so Aliyun Captcha
/// scripts cannot access the dashboard's `localStorage` or DOM.
/// Includes `http://{h} https://{h}` in `script-src` when a sanitized `Host`
/// header is present because `'self'` does not match same-host assets from an
/// opaque sandboxed iframe origin.
pub(crate) fn build_zai_captcha_csp(host: Option<&str>) -> String {
    let self_origin = match host {
        Some(h) => format!("'self' http://{h} https://{h}"),
        None => "'self'".to_string(),
    };
    format!(
        "default-src 'none'; script-src {self_origin} 'unsafe-eval' https://o.alicdn.com https://g.alicdn.com; object-src 'none'; base-uri 'none'; frame-ancestors 'self'; font-src 'self' data:; img-src 'self' data: blob: https://*.alicdn.com https://*.aliyuncs.com; style-src 'self' 'unsafe-inline' https://*.alicdn.com; style-src-elem 'self' 'unsafe-inline' https://*.alicdn.com; style-src-attr 'unsafe-inline'; connect-src https://*.alicdn.com https://*.alibaba.com https://*.aliyuncs.com;"
    )
}

fn is_panel_path(path: &str) -> bool {
    path == "/admin/panel" || path == "/admin/panel/"
}

fn is_zai_captcha_path(path: &str) -> bool {
    path == "/admin/zai-captcha.html"
}

/// Whether the path belongs to the public, anonymous money surface.
fn is_public_money_surface(path: &str) -> bool {
    path == "/checkout" || path == "/checkout.js" || path == "/terms" || path.starts_with("/v1/")
}

/// Axum middleware fn: see module docs.
pub async fn security_headers(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let path = req.uri().path();
    let zai_captcha_surface = is_zai_captcha_path(path);
    let allow_frame_self = is_panel_path(path) || zai_captcha_surface;
    let public_money_surface = is_public_money_surface(path);
    let csp_value = if public_money_surface {
        HeaderValue::from_static(CSP_PUBLIC_MONEY_SURFACE)
    } else if zai_captcha_surface {
        let csp = build_zai_captcha_csp(sanitized_host(&req));
        HeaderValue::from_str(&csp).unwrap_or_else(|_| {
            HeaderValue::from_str(&build_zai_captcha_csp(None))
                .unwrap_or_else(|_| HeaderValue::from_static("default-src 'none'"))
        })
    } else {
        let csp = if allow_frame_self {
            build_csp_with_frame_ancestors_self(sanitized_host(&req))
        } else {
            build_csp(sanitized_host(&req))
        };
        // `build_csp` only interpolates a host that passed `sanitized_host`,
        // so the value is always visible ASCII; fall back to the static
        // policy lazily only if header conversion ever fails.
        HeaderValue::from_str(&csp).unwrap_or_else(|_| {
            let fallback_prefix = if allow_frame_self {
                build_csp_with_frame_ancestors_self(None)
            } else {
                build_csp(None)
            };
            HeaderValue::from_str(&fallback_prefix)
                .unwrap_or_else(|_| HeaderValue::from_static("default-src 'self'"))
        })
    };
    // Security (OP-21): HSTS is only meaningful when the deployment actually
    // serves TLS. The binary itself is plain HTTP, so emit the header only
    // when the request demonstrably arrived over HTTPS through a TRUSTED
    // reverse proxy (`X-Forwarded-Proto: https` from a trusted peer) — an
    // untrusted client must not be able to pin HSTS for other users.
    let served_over_tls = req
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|ci| ci.0)
        .is_some_and(|peer| {
            crate::client_ip::is_trusted_proxy(peer.ip(), &state.config().server.trusted_proxies)
        })
        && req
            .headers()
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.eq_ignore_ascii_case("https"));
    let mut response = next.run(req).await;
    let headers = response.headers_mut();
    if served_over_tls {
        headers.insert(
            header::STRICT_TRANSPORT_SECURITY,
            HeaderValue::from_static("max-age=31536000; includeSubDomains"),
        );
    }
    // ROOT FIX (missing Referrer/Permissions policies, audit A5-02): the
    // checkout is the one page whose URL can carry a capability (the
    // recovery receipt) and whose responses can carry a revealed key. A
    // strict Referrer-Policy guarantees no full/partial URL ever leaks to a
    // third party through a Referer header, on every surface.
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        axum::http::HeaderName::from_static("permissions-policy"),
        HeaderValue::from_static("camera=(), microphone=(), geolocation=(), payment=()"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if allow_frame_self {
        headers.insert(
            header::X_FRAME_OPTIONS,
            HeaderValue::from_static("SAMEORIGIN"),
        );
    } else {
        headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    }
    headers.insert(header::CONTENT_SECURITY_POLICY, csp_value);
    response
}

#[cfg(test)]
#[path = "../../tests/unit/middleware__security_headers.rs"]
mod tests;
