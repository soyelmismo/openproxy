//! CodeBuddy (`@tencent-ai/codebuddy-code`) OAuth 2.0 provider.
//!
//! Implements Tencent CodeBuddy CLI External Link / Device Code authorization flow:
//! - State Request: `POST https://www.workbuddy.ai/v2/plugin/auth/state?platform=CLI` with body `{}`.
//!   Returns `state` (UUID) and `authUrl` (verification URL for the user to open in the browser).
//! - Polling: `GET https://www.workbuddy.ai/v2/plugin/auth/token?state={state}`.
//!   While response is `{"code": 11217, "msg": "login ing..."}`, returns pending (`None`).
//!   On success (`code: 0`), extracts `accessToken`, `refreshToken`, `expiresIn`, `tokenType: "Bearer"`.
//! - Refresh: `POST https://www.workbuddy.ai/v2/plugin/auth/token/refresh` with body `{}` and
//!   headers `X-Refresh-Token: <refreshToken>` and `X-Auth-Refresh-Source: plugin`.

use std::sync::Arc;

use openproxy_adapters::upstream::{UpstreamClient, UpstreamRequest};
use openproxy_db::secrets::MasterKey;

use crate::error::{CoreError, Result};
use crate::ids::AccountId;
use crate::oauth::{DbRef, DeviceAuthorizationResponse, OAuthFlow, OAuthProvider, TokenResponse};
use rusqlite::OptionalExtension;

pub const DEFAULT_CODEBUDDY_BASE_URL: &str = "https://www.workbuddy.ai/v2";
pub const CN_CODEBUDDY_BASE_URL: &str = "https://www.workbuddy.cn/v2";
pub const MIRROR_CODEBUDDY_BASE_URL: &str = "https://copilot.tencent.com/v2";
pub const LEGACY_CODEBUDDY_BASE_URL: &str = "https://www.workbuddy.ai/v2";
pub const CODEBUDDY_STATE_PATH: &str = "/plugin/auth/state?platform=CLI";
pub const CODEBUDDY_TOKEN_PATH: &str = "/plugin/auth/token";
pub const CODEBUDDY_REFRESH_PATH: &str = "/plugin/auth/token/refresh";

pub const LOGIN_TOKEN_PENDING_CODE: i64 = 11217;
pub const LOGIN_ACCOUNT_PENDING_CODE: i64 = 12151;

/// Maximum TTL before proactive refresh, 20 hours.
///
/// Upstream `expiresIn` is astronomical (about a year), but the Tencent Keycloak
/// SSO session revokes after 24 idle hours, so 72,000s keeps the background refresh
/// well inside that deadline.
pub const CODEBUDDY_MAX_EXPIRES_IN_SECS: u64 = 72_000;

/// Canonical base URL for CodeBuddy calls, honouring
/// `OPENPROXY_CODEBUDDY_BASE_URL` / `OPENPROXY_CODEBUDDY_AUTH_BASE_URL`.
pub fn codebuddy_base_url() -> String {
    std::env::var("OPENPROXY_CODEBUDDY_BASE_URL")
        .or_else(|_| std::env::var("OPENPROXY_CODEBUDDY_AUTH_BASE_URL"))
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_CODEBUDDY_BASE_URL.to_string())
}

/// Numeric return code from the standard envelope or the nested response.
pub(crate) fn read_envelope_code(val: &serde_json::Value) -> Option<i64> {
    if let Some(code) = val.get("code").and_then(serde_json::Value::as_i64) {
        return Some(code);
    }
    let resp = val.get("response")?;
    resp.get("data")
        .and_then(|d| d.get("code"))
        .or_else(|| resp.get("code"))
        .and_then(serde_json::Value::as_i64)
}

fn apply_codebuddy_no_auth_headers(req: &mut UpstreamRequest) {
    req.headers.insert(
        http::header::HeaderName::from_static("x-no-authorization"),
        http::HeaderValue::from_static("true"),
    );
    req.headers.insert(
        http::header::HeaderName::from_static("x-no-user-id"),
        http::HeaderValue::from_static("true"),
    );
    req.headers.insert(
        http::header::HeaderName::from_static("x-no-enterprise-id"),
        http::HeaderValue::from_static("true"),
    );
    req.headers.insert(
        http::header::HeaderName::from_static("x-no-department-info"),
        http::HeaderValue::from_static("true"),
    );
    openproxy_adapters::apply_codebuddy_spoofing_headers(req);
}

fn parse_codebuddy_token_response(
    data: &serde_json::Value,
    access_token: &str,
    fallback_refresh_token: Option<&str>,
) -> TokenResponse {
    let refresh_token = data
        .get("refreshToken")
        .or_else(|| data.get("refresh_token"))
        .and_then(serde_json::Value::as_str)
        .map(ToString::to_string)
        .or_else(|| fallback_refresh_token.map(ToString::to_string));

    let raw_expires_in = data
        .get("expiresIn")
        .or_else(|| data.get("expires_in"))
        .and_then(serde_json::Value::as_u64);
    let raw_expires_at = data
        .get("expiresAt")
        .or_else(|| data.get("expires_at"))
        .and_then(serde_json::Value::as_str);
    let expires_in = super::parse_expires_in(raw_expires_in, raw_expires_at)
        .map(|secs| secs.min(CODEBUDDY_MAX_EXPIRES_IN_SECS))
        .or(Some(CODEBUDDY_MAX_EXPIRES_IN_SECS));

    let token_type = data
        .get("tokenType")
        .or_else(|| data.get("token_type"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("Bearer")
        .to_string();

    let id_token = data
        .get("idToken")
        .or_else(|| data.get("id_token"))
        .and_then(serde_json::Value::as_str)
        .map(ToString::to_string);

    TokenResponse {
        access_token: access_token.to_string(),
        token_type,
        expires_in,
        refresh_token,
        scope: None,
        id_token,
    }
}

#[derive(Clone, Default)]
pub struct CodeBuddyOAuthProvider {
    custom_base_url: Option<String>,
}

impl CodeBuddyOAuthProvider {
    pub fn new() -> Self {
        Self {
            custom_base_url: None,
        }
    }

    pub fn with_base_url(base_url: impl Into<String>) -> Self {
        Self {
            custom_base_url: Some(base_url.into()),
        }
    }

    pub fn base_url(&self) -> String {
        if let Some(ref base) = self.custom_base_url {
            return base.clone();
        }
        codebuddy_base_url()
    }

    pub fn candidate_base_urls(&self) -> Vec<String> {
        if let Some(ref base) = self.custom_base_url {
            return vec![base.clone()];
        }
        let base = codebuddy_base_url();
        let mut list = vec![base.clone()];
        if base.contains("127.0.0.1") || base.contains("localhost") {
            return list;
        }
        for fallback in [
            DEFAULT_CODEBUDDY_BASE_URL,
            CN_CODEBUDDY_BASE_URL,
            MIRROR_CODEBUDDY_BASE_URL,
        ] {
            if !list
                .iter()
                .any(|u| u.trim_end_matches('/') == fallback.trim_end_matches('/'))
            {
                list.push(fallback.to_string());
            }
        }
        list
    }
}

impl OAuthProvider for CodeBuddyOAuthProvider {
    fn name(&self) -> &'static str {
        "codebuddy"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["codebuddy-code", "@tencent-ai/codebuddy-code"]
    }

    fn flow(&self) -> OAuthFlow {
        OAuthFlow::DeviceCode
    }

    fn build_auth_url(
        &self,
        _redirect_uri: &str,
    ) -> impl std::future::Future<Output = Result<(String, String, String, String)>> + Send {
        std::future::ready(Err(CoreError::Validation(
            "codebuddy uses device code flow, not PKCE".into(),
        )))
    }

    fn exchange_code(
        &self,
        _code: &str,
        _code_verifier: &str,
        _upstream_client: &Arc<UpstreamClient>,
        _redirect_uri: &str,
    ) -> impl std::future::Future<Output = Result<TokenResponse>> + Send {
        std::future::ready(Err(CoreError::Validation(
            "codebuddy uses device code flow, not authorization code".into(),
        )))
    }

    async fn request_device_code(
        &self,
        upstream_client: &Arc<UpstreamClient>,
    ) -> Result<DeviceAuthorizationResponse> {
        let mut last_err = None;

        for base in self.candidate_base_urls() {
            let trimmed_base = base.trim_end_matches('/');
            let url = format!("{trimmed_base}{CODEBUDDY_STATE_PATH}");

            let mut req = UpstreamRequest::post_json(&url, bytes::Bytes::from_static(b"{}"))
                .with_accept_json();
            req.headers.insert(
                http::header::CONTENT_TYPE,
                http::HeaderValue::from_static("application/json"),
            );
            apply_codebuddy_no_auth_headers(&mut req);

            let (status, body) =
                match super::call_oauth(upstream_client, req, "codebuddy device state request")
                    .await
                {
                    Ok(pair) => pair,
                    Err(e) => {
                        last_err = Some(e);
                        continue;
                    }
                };

            super::check_oauth_status(status, "codebuddy", &body)?;

            let json: serde_json::Value = serde_json::from_slice(&body)
                .map_err(|e| CoreError::Parse(format!("codebuddy device state parse: {e}")))?;

            if let Some(code) = read_envelope_code(&json)
                && code != 0
            {
                let msg = json
                    .get("msg")
                    .or_else(|| json.get("message"))
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("unknown error");
                return Err(CoreError::upstream_error(
                    status.as_u16(),
                    "codebuddy",
                    "<oauth>",
                    format!("codebuddy device state failed [code {code}]: {msg}"),
                    false,
                ));
            }

            let data = json.get("data").unwrap_or(&json);
            let state = data
                .get("state")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| CoreError::Parse("codebuddy device state missing 'state'".into()))?;
            let auth_url = data
                .get("authUrl")
                .or_else(|| data.get("auth_url"))
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| {
                    CoreError::Parse("codebuddy device state missing 'authUrl'".into())
                })?;

            return Ok(DeviceAuthorizationResponse {
                device_code: state.to_string(),
                user_code: state.to_string(),
                verification_uri: auth_url.to_string(),
                verification_uri_complete: Some(auth_url.to_string()),
                expires_in: Some(300),
                interval: Some(2),
            });
        }

        Err(last_err.unwrap_or_else(|| {
            CoreError::UpstreamConnection("all codebuddy base urls failed".into())
        }))
    }

    async fn poll_device_token(
        &self,
        device_code: &str,
        upstream_client: &Arc<UpstreamClient>,
    ) -> Result<Option<TokenResponse>> {
        let mut last_err = None;

        for base in self.candidate_base_urls() {
            let trimmed_base = base.trim_end_matches('/');
            let encoded_state = urlencoding::encode(device_code);
            let url = format!("{trimmed_base}{CODEBUDDY_TOKEN_PATH}?state={encoded_state}");

            let mut req = UpstreamRequest::get_json(&url);
            apply_codebuddy_no_auth_headers(&mut req);

            let (status, body) = match super::call_oauth(
                upstream_client,
                req,
                "codebuddy device token poll",
            )
            .await
            {
                Ok(pair) => pair,
                Err(e) => {
                    last_err = Some(e);
                    continue;
                }
            };

            // 404 / 428 is the standard pending response
            if status.as_u16() == 404 || status.as_u16() == 428 {
                return Ok(None);
            }

            let json_res: std::result::Result<serde_json::Value, _> = serde_json::from_slice(&body);
            if let Ok(json) = json_res {
                if let Some(code) = read_envelope_code(&json) {
                    if code == LOGIN_TOKEN_PENDING_CODE || code == LOGIN_ACCOUNT_PENDING_CODE {
                        return Ok(None);
                    }
                    if code != 0 {
                        let msg = json
                            .get("msg")
                            .or_else(|| json.get("message"))
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("unknown error");
                        return Err(CoreError::upstream_error(
                            status.as_u16(),
                            "codebuddy",
                            "<oauth>",
                            format!("codebuddy login poll failed [code {code}]: {msg}"),
                            false,
                        ));
                    }
                } else if let Some(msg) = json.get("msg").and_then(serde_json::Value::as_str)
                    && msg.contains("login ing")
                {
                    return Ok(None);
                }

                super::check_oauth_status(status, "codebuddy", &body)?;

                let data = json.get("data").unwrap_or(&json);
                let Some(access_token) = data
                    .get("accessToken")
                    .or_else(|| data.get("access_token"))
                    .and_then(serde_json::Value::as_str)
                else {
                    if let Some(msg) = json.get("msg").and_then(serde_json::Value::as_str)
                        && msg.contains("login ing")
                    {
                        return Ok(None);
                    }
                    return Err(CoreError::Parse(
                        "codebuddy token response missing 'accessToken'".into(),
                    ));
                };

                return Ok(Some(parse_codebuddy_token_response(
                    data,
                    access_token,
                    None,
                )));
            }

            super::check_oauth_status(status, "codebuddy", &body)?;
            return Err(CoreError::Parse("codebuddy poll invalid JSON".into()));
        }

        Err(last_err.unwrap_or_else(|| {
            CoreError::UpstreamConnection("all codebuddy base urls failed".into())
        }))
    }

    async fn refresh_token(
        &self,
        refresh_token: &str,
        upstream_client: &Arc<UpstreamClient>,
        _account_id: AccountId,
        _db: DbRef<'_>,
    ) -> Result<TokenResponse> {
        let mut last_err = None;

        for base in self.candidate_base_urls() {
            let trimmed_base = base.trim_end_matches('/');
            let url = format!("{trimmed_base}{CODEBUDDY_REFRESH_PATH}");

            let mut req = UpstreamRequest::post_json(&url, bytes::Bytes::from_static(b"{}"))
                .with_accept_json();
            req.headers.insert(
                http::header::CONTENT_TYPE,
                http::HeaderValue::from_static("application/json"),
            );
            if let Ok(val) = http::HeaderValue::from_str(refresh_token) {
                req.headers.insert(
                    http::header::HeaderName::from_static("x-refresh-token"),
                    val,
                );
            }
            req.headers.insert(
                http::header::HeaderName::from_static("x-auth-refresh-source"),
                http::HeaderValue::from_static("plugin"),
            );
            if let Ok(uri) = url.parse::<http::Uri>()
                && let Some(host) = uri.host()
                && let Ok(val) = http::HeaderValue::from_str(host)
            {
                req.headers
                    .insert(http::HeaderName::from_static("x-domain"), val);
            }
            openproxy_adapters::apply_codebuddy_spoofing_headers(&mut req);

            let (status, body) =
                match super::call_oauth(upstream_client, req, "codebuddy token refresh").await {
                    Ok(pair) => pair,
                    Err(e) => {
                        last_err = Some(e);
                        continue;
                    }
                };

            if let Err(e) = super::check_oauth_status(status, "codebuddy", &body) {
                if status == http::StatusCode::BAD_REQUEST
                    || status == http::StatusCode::UNAUTHORIZED
                    || status == http::StatusCode::FORBIDDEN
                {
                    return Err(e);
                }
                last_err = Some(e);
                continue;
            }

            let json: serde_json::Value = match serde_json::from_slice(&body) {
                Ok(j) => j,
                Err(e) => {
                    last_err = Some(CoreError::Parse(format!(
                        "codebuddy token refresh parse: {e}"
                    )));
                    continue;
                }
            };

            if let Some(code) = read_envelope_code(&json)
                && code != 0
            {
                let msg = json
                    .get("msg")
                    .or_else(|| json.get("message"))
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("unknown error");
                let err = CoreError::upstream_error(
                    status.as_u16(),
                    "codebuddy",
                    "<oauth-refresh>",
                    format!("codebuddy refresh failed [code {code}]: {msg}"),
                    false,
                );
                if code == 12153 || code == 11140 || code == 14015 {
                    return Err(err);
                }
                last_err = Some(err);
                continue;
            }

            let data = json.get("data").unwrap_or(&json);
            let Some(access_token) = data
                .get("accessToken")
                .or_else(|| data.get("access_token"))
                .and_then(serde_json::Value::as_str)
            else {
                last_err = Some(CoreError::Parse(
                    "codebuddy refresh missing 'accessToken'".into(),
                ));
                continue;
            };

            return Ok(parse_codebuddy_token_response(
                data,
                access_token,
                Some(refresh_token),
            ));
        }

        Err(last_err.unwrap_or_else(|| {
            CoreError::UpstreamConnection("all codebuddy base urls failed".into())
        }))
    }

    fn email_from_token(&self, token: &TokenResponse) -> Option<String> {
        super::extract_email_from_token(token)
    }

    fn provider_specific_from_token(&self, token: &TokenResponse) -> Option<String> {
        let mut meta = serde_json::Map::new();
        meta.insert(
            "token_type".to_string(),
            serde_json::Value::String(token.token_type.clone()),
        );
        if let Some(exp) = token.expires_in {
            meta.insert(
                "expires_in".to_string(),
                serde_json::Value::Number(exp.into()),
            );
        }
        meta.insert(
            "credit_balance".to_string(),
            serde_json::Value::Number(100.into()),
        );
        meta.insert(
            "total_credits".to_string(),
            serde_json::Value::Number(100.into()),
        );
        meta.insert(
            "provider".to_string(),
            serde_json::Value::String("codebuddy".to_string()),
        );
        serde_json::to_string(&meta).ok()
    }

    async fn post_exchange(
        &self,
        account_id: AccountId,
        db_pool: &Arc<openproxy_db::DbPool>,
        master_key: &MasterKey,
        upstream: &Arc<UpstreamClient>,
    ) -> Result<()> {
        let pool = Arc::clone(db_pool);
        let key = master_key.clone();
        let decrypted_token = tokio::task::spawn_blocking(move || {
            let conn = pool.reader();
            crate::accounts::decrypt_access_token(&conn, account_id, &key)
        })
        .await
        .map_err(|e| CoreError::Internal(e.to_string()))??;

        let quota = crate::admin::fetch_account_quota_with_proxy(
            "codebuddy",
            upstream,
            "",
            Some(&decrypted_token),
            None,
            None,
        )
        .await;

        let pool = Arc::clone(db_pool);
        let key = master_key.clone();
        let quota_clone = quota.clone();
        tokio::task::spawn_blocking(move || {
            let conn = pool.writer();
            openproxy_db::accounts::set_quota(&conn, account_id, &quota_clone)?;
            if let Some(limit) = quota_clone.session_limit {
                let used = quota_clone.session_used.unwrap_or(0);
                let balance = (limit - used).max(0);
                update_codebuddy_credit_balance(&conn, account_id, balance, limit, &key)?;
            }
            Ok::<(), CoreError>(())
        })
        .await
        .map_err(|e| CoreError::Internal(e.to_string()))??;

        Ok(())
    }
}

/// Refresh `oauth_provider_specific` with real credit balances, dropping the
/// legacy checkin fields.
pub fn update_codebuddy_credit_balance(
    conn: &rusqlite::Connection,
    account_id: AccountId,
    balance: i64,
    total: i64,
    master_key: &MasterKey,
) -> Result<()> {
    let raw_meta: Option<String> = conn
        .query_row(
            "SELECT oauth_provider_specific FROM accounts WHERE id = ?1",
            rusqlite::params![account_id.0],
            |row| row.get(0),
        )
        .optional()
        .map_err(openproxy_db::error::map_db_error_ctx("get codebuddy meta"))?
        .flatten();

    let mut map: serde_json::Map<String, serde_json::Value> = if let Some(ref enc) = raw_meta {
        if let Some(decrypted) =
            openproxy_db::accounts::decrypt_oauth_provider_specific(Some(enc.as_str()), master_key)
        {
            serde_json::from_str(&decrypted).unwrap_or_default()
        } else if let Ok(parsed) = serde_json::from_str(enc) {
            parsed
        } else {
            serde_json::Map::new()
        }
    } else {
        serde_json::Map::new()
    };

    // legacy checkin fields were placeholders, not real balances
    map.remove("last_checkin_date");
    map.remove("streak_days");

    map.insert(
        "credit_balance".into(),
        serde_json::Value::Number(balance.into()),
    );
    map.insert(
        "total_credits".into(),
        serde_json::Value::Number(total.into()),
    );
    map.insert(
        "provider".into(),
        serde_json::Value::String("codebuddy".into()),
    );

    let updated_json = serde_json::to_string(&map)
        .map_err(|e| CoreError::Parse(format!("serialize meta: {e}")))?;
    let encrypted =
        openproxy_db::accounts::encrypt_oauth_provider_specific(&updated_json, master_key)?;

    conn.execute(
        "UPDATE accounts SET oauth_provider_specific = ?1 WHERE id = ?2",
        rusqlite::params![encrypted, account_id.0],
    )
    .map_err(openproxy_db::error::map_db_error_ctx(
        "update codebuddy credit_balance",
    ))?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apply_codebuddy_no_auth_headers_sets_all_four_flags() {
        let mut req = UpstreamRequest::get_json("https://www.workbuddy.ai/v2/plugin/auth/token");
        apply_codebuddy_no_auth_headers(&mut req);

        for name in [
            "x-no-authorization",
            "x-no-user-id",
            "x-no-enterprise-id",
            "x-no-department-info",
        ] {
            assert_eq!(
                req.headers.get(name).and_then(|v| v.to_str().ok()),
                Some("true"),
                "header {name} must be set to 'true'"
            );
        }
    }

    #[test]
    fn parse_codebuddy_token_response_handles_camel_snake_fallback_and_ttl_clamp() {
        // camelCase with huge expiresIn must clamp to CODEBUDDY_MAX_EXPIRES_IN_SECS
        let camel = serde_json::json!({
            "refreshToken": "rt-camel",
            "expiresIn": 31_536_000u64,
            "tokenType": "CustomBearer",
            "idToken": "id-camel"
        });
        let tok_camel = parse_codebuddy_token_response(&camel, "at-camel", Some("rt-fallback"));
        assert_eq!(tok_camel.access_token, "at-camel");
        assert_eq!(tok_camel.refresh_token.as_deref(), Some("rt-camel"));
        assert_eq!(tok_camel.expires_in, Some(CODEBUDDY_MAX_EXPIRES_IN_SECS));
        assert_eq!(tok_camel.token_type, "CustomBearer");
        assert_eq!(tok_camel.id_token.as_deref(), Some("id-camel"));

        // snake_case omitting refresh_token/token_type/expires_in uses fallback + defaults
        let snake = serde_json::json!({
            "expires_in": 1800u64,
            "id_token": "id-snake"
        });
        let tok_snake = parse_codebuddy_token_response(&snake, "at-snake", Some("rt-fallback"));
        assert_eq!(tok_snake.access_token, "at-snake");
        assert_eq!(tok_snake.refresh_token.as_deref(), Some("rt-fallback"));
        assert_eq!(tok_snake.expires_in, Some(1800));
        assert_eq!(tok_snake.token_type, "Bearer");
        assert_eq!(tok_snake.id_token.as_deref(), Some("id-snake"));

        // missing both expires_in and expires_at defaults to CODEBUDDY_MAX_EXPIRES_IN_SECS
        let minimal = serde_json::json!({});
        let tok_min = parse_codebuddy_token_response(&minimal, "at-min", None);
        assert_eq!(tok_min.refresh_token, None);
        assert_eq!(tok_min.expires_in, Some(CODEBUDDY_MAX_EXPIRES_IN_SECS));
        assert_eq!(tok_min.token_type, "Bearer");
    }
}
