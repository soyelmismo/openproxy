//! Shared OAuth utilities and abstractions.

use crate::error::{CoreError, Result};
use openproxy_types::oauth::TokenResponse;

/// OAuth base URLs and endpoint paths, with environment variable overrides and
/// test mocks.
#[derive(Clone, Debug)]
pub struct OAuthEndpointResolver {
    env_var: &'static str,
    default_base: &'static str,
    custom_base: Option<String>,
}

impl OAuthEndpointResolver {
    pub const fn new(env_var: &'static str, default_base: &'static str) -> Self {
        Self {
            env_var,
            default_base,
            custom_base: None,
        }
    }

    pub fn with_custom_base(mut self, base: impl Into<String>) -> Self {
        self.custom_base = Some(base.into());
        self
    }

    pub fn has_custom_base(&self) -> bool {
        self.custom_base.is_some()
    }

    pub fn base_url(&self) -> String {
        if let Some(ref base) = self.custom_base {
            return base.clone();
        }
        std::env::var(self.env_var).unwrap_or_else(|_| self.default_base.to_string())
    }

    pub fn url_with_path(&self, path: &str) -> String {
        let base = self.base_url();
        let base = base.trim_end_matches('/');
        let path = path.trim_start_matches('/');
        format!("{base}/{path}")
    }
}

/// Check an OAuth response status, mapping a non-success code to `CoreError`.
pub fn check_oauth_status(status: http::StatusCode, provider: &str, body: &[u8]) -> Result<()> {
    if !status.is_success() {
        return Err(CoreError::upstream_error(
            status.as_u16(),
            provider,
            "<oauth>",
            String::from_utf8_lossy(body).to_string(),
            false,
        ));
    }
    Ok(())
}

/// Best available email or display name from a `TokenResponse`: `id_token` first,
/// then the `access_token` JWT payload (minus any `Bearer ` / `workos:` prefix).
pub fn extract_email_from_token(token: &TokenResponse) -> Option<String> {
    let extract = |claims: &serde_json::Value| -> Option<String> {
        claims
            .get("email")
            .and_then(|v| v.as_str())
            .filter(|v| !v.is_empty())
            .or_else(|| {
                claims
                    .get("name")
                    .and_then(|v| v.as_str())
                    .filter(|v| !v.is_empty())
            })
            .map(ToString::to_string)
    };

    if let Some(ref id_jwt) = token.id_token
        && let Some(claims) = openproxy_adapters::jwt::payload_json(id_jwt)
        && let Some(val) = extract(&claims)
    {
        return Some(val);
    }

    let jwt = token
        .access_token
        .strip_prefix("Bearer ")
        .unwrap_or(&token.access_token)
        .strip_prefix("workos:")
        .unwrap_or(&token.access_token);
    let claims = openproxy_adapters::jwt::payload_json(jwt)?;
    extract(&claims)
}

/// Parse token expiration duration in seconds from an optional `expires_in`
/// (relative seconds) and/or an optional `expires_at` (RFC3339 or ISO timestamp).
///
/// If `expires_in` is provided, it is returned directly. If only `expires_at` is
/// provided, it is parsed and the remaining duration until that timestamp (in seconds,
/// clamped to 0) is returned.
pub fn parse_expires_in(expires_in: Option<u64>, expires_at: Option<&str>) -> Option<u64> {
    if let Some(secs) = expires_in {
        return Some(secs);
    }
    if let Some(ts) = expires_at
        && let Ok(dt) = openproxy_types::timestamp::parse_timestamp(ts)
    {
        let diff = dt
            .with_timezone(&chrono::Utc)
            .signed_duration_since(chrono::Utc::now());
        return Some(diff.num_seconds().max(0) as u64);
    }
    None
}

/// One named parameter from a URL query string.
pub fn extract_query_param(query: &str, param: &str) -> Option<String> {
    for part in query.split('&') {
        if let Some((k, v)) = part.split_once('=')
            && k.trim() == param
        {
            return Some(v.trim().to_string());
        }
    }
    None
}

/// Extract the authorization `code` and optional `state` from whatever the user
/// pasted: a raw code (`"code-12345"`), a `#`-joined fragment, an HTTP callback
/// URL, a custom desktop protocol URL, or an `apiKey` parameter.
pub fn parse_oauth_callback_input(input: &str) -> (String, Option<String>) {
    let trimmed = input.trim();
    if let Some((_, query)) = trimmed.split_once('?') {
        let code_from_query = extract_query_param(query, "code")
            .or_else(|| extract_query_param(query, "apiKey"))
            .or_else(|| extract_query_param(query, "token"))
            .or_else(|| extract_query_param(query, "key"));
        let state_from_query = extract_query_param(query, "state");
        (
            code_from_query.unwrap_or_else(|| trimmed.to_string()),
            state_from_query,
        )
    } else if let Some((c, s)) = trimmed.split_once('#') {
        (c.trim().to_string(), Some(s.trim().to_string()))
    } else {
        (trimmed.to_string(), None)
    }
}

/// Default timeout for acquiring the shared SQLite writer lock in OAuth hooks.
pub const DEFAULT_WRITER_LOCK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Decrypt an account's OAuth access token on the blocking pool via `db_pool.spawn_read`.
pub async fn decrypt_access_token_async(
    db_pool: &std::sync::Arc<openproxy_db::DbPool>,
    account_id: crate::ids::AccountId,
    master_key: &openproxy_db::secrets::MasterKey,
) -> Result<String> {
    let key = master_key.clone();
    db_pool
        .spawn_read(move |conn| crate::accounts::decrypt_access_token(conn, account_id, &key))
        .await
}

/// Build an `UpstreamRequest` POSTing `application/x-www-form-urlencoded` params.
pub fn post_form_request(
    url: impl Into<String>,
    params: &[(&str, &str)],
) -> openproxy_adapters::upstream::UpstreamRequest {
    let body = crate::oauth::generic::urlencoded_body(params);
    let mut req = openproxy_adapters::upstream::UpstreamRequest::post_json(url, body);
    req.headers.insert(
        http::header::CONTENT_TYPE,
        http::HeaderValue::from_static("application/x-www-form-urlencoded"),
    );
    req
}

/// Classify RFC 8628 HTTP 400/428 device-token poll responses.
///
/// Returns `Some(Ok(None))` for `authorization_pending` / `slow_down` (or bare
/// HTTP 428), `Some(Err(CoreError::Validation(..)))` for terminal
/// `access_denied` / `expired_token`, and `None` for all other responses so
/// callers fall through to `check_oauth_status` and token parsing.
pub fn classify_rfc8628_poll_response(
    status: http::StatusCode,
    body: &[u8],
    provider_label: &str,
) -> Option<Result<Option<TokenResponse>>> {
    let code = status.as_u16();
    if code != 400 && code != 428 {
        return None;
    }
    if let Ok(err_json) = serde_json::from_slice::<serde_json::Value>(body) {
        let error = err_json.get("error").and_then(serde_json::Value::as_str);
        if matches!(error, Some("authorization_pending" | "slow_down")) {
            return Some(Ok(None));
        }
        if let Some(err_code @ ("access_denied" | "expired_token")) = error {
            return Some(Err(CoreError::Validation(format!(
                "{provider_label} device authorization {err_code}"
            ))));
        }
    }
    if code == 428 {
        return Some(Ok(None));
    }
    None
}

#[cfg(test)]
#[path = "../../tests/unit/oauth__util.rs"]
mod tests;
