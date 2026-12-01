//! EAC Gateway OAuth 2.0 provider (Device Code flow).
//!
//! Implements device code authorization against EAC Gateway:
//! - Start: `GET https://ourfreemodel.beichenapi.com/eac/auth/github/start?link={link}`
//! - Poll: `GET https://ourfreemodel.beichenapi.com/eac/auth/poll?link={link}&retain=1`
//! - Ack: `POST https://ourfreemodel.beichenapi.com/eac/auth/ack?link={link}`

use crate::error::{CoreError, Result};
use crate::ids::AccountId;
use crate::oauth::{DbRef, DeviceAuthorizationResponse, OAuthFlow, OAuthProvider, TokenResponse};
use openproxy_adapters::upstream::{UpstreamClient, UpstreamRequest};
use openproxy_db::secrets::MasterKey;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

pub const EAC_DEFAULT_AUTH_BASE: &str = "https://ourfreemodel.beichenapi.com/eac";
pub const EAC_DEFAULT_POLL_INTERVAL_SECS: u64 = 3;
pub const EAC_DEFAULT_EXPIRES_IN_SECS: u64 = 900;
pub const EAC_TOKEN_EXPIRES_IN_SECS: u64 = 31_536_000;
pub const EAC_USER_AGENT: &str = "dsh-our-free-model";

/// Strips trailing slashes and optional `/v1` suffix from base URL to obtain
/// the auth root.
pub fn clean_eac_auth_root(url: &str) -> String {
    let trimmed = url.trim().trim_end_matches('/');
    if let Some(stripped) = trimmed.strip_suffix("/v1") {
        stripped.trim_end_matches('/').to_string()
    } else {
        trimmed.to_string()
    }
}

/// Resolves the EAC auth root from env or default constant.
pub fn resolve_eac_auth_root() -> String {
    if let Ok(env) = std::env::var("OPENPROXY_EAC_BASE_URL")
        && !env.trim().is_empty()
    {
        return clean_eac_auth_root(env.trim());
    }
    if let Ok(env) = std::env::var("EAC_BASE_URL")
        && !env.trim().is_empty()
    {
        return clean_eac_auth_root(env.trim());
    }
    clean_eac_auth_root(EAC_DEFAULT_AUTH_BASE)
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct EacAccountMeta {
    #[serde(default)]
    pub login: String,
    #[serde(default)]
    pub avatar: String,
    #[serde(default = "default_auth_provider")]
    pub auth_provider: String,
}

fn default_auth_provider() -> String {
    "github".to_string()
}

#[derive(Clone, Default)]
pub struct EacOAuthProvider;

impl EacOAuthProvider {
    pub fn new() -> Self {
        Self
    }

    /// Sends confirmation ACK to EAC gateway after token acquisition.
    /// If network or timeout errors occur, the failure is ignored so as not to
    /// invalidate the token already acquired.
    pub async fn send_ack(
        upstream_client: &Arc<UpstreamClient>,
        auth_root: &str,
        device_code: &str,
        user_token: &str,
    ) {
        let encoded_link = urlencoding::encode(device_code);
        let ack_url = format!("{auth_root}/auth/ack?link={encoded_link}");
        let mut req = UpstreamRequest::post_json(&ack_url, bytes::Bytes::new()).with_accept_json();
        req.headers.insert(
            http::header::USER_AGENT,
            http::HeaderValue::from_static(EAC_USER_AGENT),
        );
        if let Ok(val) = http::HeaderValue::from_str(user_token) {
            req.headers
                .insert(http::header::HeaderName::from_static("x-ofm-user"), val);
        }

        let _ = super::call_oauth(upstream_client, req, "eac send_ack").await;
    }
}

impl OAuthProvider for EacOAuthProvider {
    fn name(&self) -> &'static str {
        "eac"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["eac-gateway", "ofm"]
    }

    fn flow(&self) -> OAuthFlow {
        OAuthFlow::DeviceCode
    }

    async fn request_device_code(
        &self,
        upstream_client: &Arc<UpstreamClient>,
    ) -> Result<DeviceAuthorizationResponse> {
        let link = uuid::Uuid::new_v4().simple().to_string();
        let user_code: String = link.chars().take(8).collect::<String>().to_uppercase();
        let auth_root = resolve_eac_auth_root();
        let start_url = format!("{auth_root}/auth/github/start?link={link}");

        let mut req = UpstreamRequest::get(&start_url);
        req.headers.insert(
            http::header::ACCEPT,
            http::HeaderValue::from_static("application/json, text/html, */*"),
        );
        req.headers.insert(
            http::header::USER_AGENT,
            http::HeaderValue::from_static(EAC_USER_AGENT),
        );

        let (status, _) =
            super::call_oauth(upstream_client, req, "eac request_device_code start").await?;

        if !status.is_success() && !status.is_redirection() {
            return Err(CoreError::upstream_error(
                status.as_u16(),
                "eac",
                "<oauth_start>",
                format!("EAC start endpoint returned HTTP {status}"),
                false,
            ));
        }

        Ok(DeviceAuthorizationResponse {
            device_code: link,
            user_code,
            verification_uri: start_url.clone(),
            verification_uri_complete: Some(start_url),
            expires_in: Some(EAC_DEFAULT_EXPIRES_IN_SECS),
            interval: Some(EAC_DEFAULT_POLL_INTERVAL_SECS),
        })
    }

    async fn poll_device_token(
        &self,
        device_code: &str,
        upstream_client: &Arc<UpstreamClient>,
    ) -> Result<Option<TokenResponse>> {
        let auth_root = resolve_eac_auth_root();
        let encoded_link = urlencoding::encode(device_code.trim());
        let poll_url = format!("{auth_root}/auth/poll?link={encoded_link}&retain=1");

        let mut req = UpstreamRequest::get_json(&poll_url);
        req.headers.insert(
            http::header::USER_AGENT,
            http::HeaderValue::from_static(EAC_USER_AGENT),
        );

        let body =
            super::call_oauth_checked(upstream_client, req, "eac", "eac poll_device_token").await?;

        let json: serde_json::Value = serde_json::from_slice(&body)
            .map_err(|e| CoreError::Parse(format!("eac poll response json parse: {e}")))?;

        let poll_status = json
            .get("status")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");

        match poll_status {
            "pending" | "unstarred" => Ok(None),
            "expired" => Err(CoreError::Validation("device code expired".into())),
            "ok" => {
                let token = json
                    .get("token")
                    .and_then(serde_json::Value::as_str)
                    .filter(|s| !s.trim().is_empty())
                    .ok_or_else(|| CoreError::Parse("eac poll response missing token".into()))?
                    .trim()
                    .to_string();

                let login = json
                    .get("login")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();

                let avatar = json
                    .get("avatar")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();

                let ack_required = json
                    .get("ackRequired")
                    .and_then(serde_json::Value::as_bool)
                    .unwrap_or(true);

                if ack_required {
                    Self::send_ack(upstream_client, &auth_root, device_code.trim(), &token).await;
                }

                let meta = EacAccountMeta {
                    login,
                    avatar,
                    auth_provider: "github".to_string(),
                };
                let id_token = serde_json::to_string(&meta).ok();

                Ok(Some(TokenResponse {
                    access_token: token,
                    token_type: "Bearer".into(),
                    expires_in: Some(EAC_TOKEN_EXPIRES_IN_SECS),
                    refresh_token: None,
                    scope: None,
                    id_token,
                }))
            }
            other => Err(CoreError::Validation(format!(
                "unexpected EAC poll status '{other}'"
            ))),
        }
    }

    fn refresh_token(
        &self,
        _refresh_token: &str,
        _upstream_client: &Arc<UpstreamClient>,
        _account_id: AccountId,
        _db: DbRef<'_>,
    ) -> impl std::future::Future<Output = Result<TokenResponse>> + Send {
        std::future::ready(Err(CoreError::Validation(
            "EAC Gateway does not use refresh tokens; re-authentication required if token expires"
                .into(),
        )))
    }

    fn provider_specific_from_token(&self, token: &TokenResponse) -> Option<String> {
        token.id_token.clone()
    }

    fn email_from_token(&self, token: &TokenResponse) -> Option<String> {
        token
            .id_token
            .as_deref()
            .and_then(|raw| serde_json::from_str::<EacAccountMeta>(raw).ok())
            .map(|m| {
                if !m.login.trim().is_empty() {
                    format!("{}@github.com", m.login.trim())
                } else {
                    String::new()
                }
            })
            .filter(|s| !s.is_empty())
    }

    async fn post_exchange(
        &self,
        account_id: AccountId,
        db_pool: &Arc<openproxy_db::DbPool>,
        master_key: &MasterKey,
        _upstream: &Arc<UpstreamClient>,
    ) -> Result<()> {
        let master_key = master_key.clone();
        db_pool
            .spawn_write_with_timeout(
                crate::oauth::util::DEFAULT_WRITER_LOCK_TIMEOUT,
                "eac post_exchange",
            move |conn| {
                let meta_raw: Option<String> = conn
                    .query_row(
                        "SELECT oauth_provider_specific FROM accounts WHERE id = ?1",
                        rusqlite::params![account_id.0],
                        |row| row.get(0),
                    )
                    .ok()
                    .flatten();

                let meta_decrypted = openproxy_db::accounts::decrypt_oauth_provider_specific(
                    meta_raw.as_deref(),
                    &master_key,
                );
                if let Some(raw) = meta_decrypted
                    && let Ok(meta) = serde_json::from_str::<EacAccountMeta>(&raw)
                {
                    let login = meta.login.trim();
                    if !login.is_empty() {
                        let label = format!("EAC ({login})");
                        let _ = conn.execute(
                            "UPDATE accounts SET label = COALESCE(NULLIF(label, ''), ?1) WHERE id = ?2",
                            rusqlite::params![label, account_id.0],
                        );
                    }
                }

                Ok(())
            },
        )
        .await
    }
}

#[cfg(test)]
#[path = "../../tests/unit/oauth__eac.rs"]
mod tests;
