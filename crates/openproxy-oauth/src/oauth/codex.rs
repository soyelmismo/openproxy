//! Codex / ChatGPT OAuth provider, using OpenAI's custom device authorization
//! flow. The ChatGPT account id from the `id_token` claims is stored as
//! `{"workspaceId": "..."}` when present.

use serde::{Deserialize, Serialize};
use std::sync::Arc;

use super::generic::{GenericOAuthProvider, OAuthRequestEncoding, OAuthSpec};
use crate::error::{CoreError, Result};
use crate::oauth::{DeviceAuthorizationResponse, OAuthFlow, OAuthProvider, TokenResponse};
use openproxy_adapters::upstream::{UpstreamClient, UpstreamRequest};

pub const CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";
pub const TOKEN_URL: &str = "https://auth.openai.com/oauth/token";
pub const DEVICE_USERCODE_URL: &str = "https://auth.openai.com/api/accounts/deviceauth/usercode";
pub const DEVICE_TOKEN_URL: &str = "https://auth.openai.com/api/accounts/deviceauth/token";
pub const VERIFICATION_URI: &str = "https://auth.openai.com/codex/device";
pub const REDIRECT_URI: &str = "https://auth.openai.com/deviceauth/callback";
pub const SCOPES: &[&str] = &["openid", "profile", "email", "offline_access"];

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CodexProviderMeta {
    #[serde(rename = "workspaceId", skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<String>,
}

fn codex_oauth_spec() -> OAuthSpec {
    OAuthSpec {
        id: "codex",
        flow: OAuthFlow::DeviceCode,
        authorize_url: None,
        token_url: TOKEN_URL,
        device_authorization_url: None,
        client_id_env: Some("OPENPROXY_CODEX_CLIENT_ID"),
        client_id_default: CLIENT_ID,
        client_secret_env: None,
        client_secret_default: None,
        scopes: SCOPES,
        auth_extra_params: &[],
        request_encoding: OAuthRequestEncoding::FormUrlEncoded,
        user_agent: Some(openproxy_adapters::adapters::codex::codex_user_agent),
    }
}

#[derive(Clone)]
pub struct CodexOAuthProvider {
    generic: GenericOAuthProvider,
    resolver: super::OAuthEndpointResolver,
}

impl CodexOAuthProvider {
    pub fn new() -> Self {
        Self {
            generic: GenericOAuthProvider::new(codex_oauth_spec()),
            resolver: super::OAuthEndpointResolver::new(
                "OPENPROXY_CODEX_AUTH_BASE_URL",
                "https://auth.openai.com",
            ),
        }
    }

    pub fn with_base_url(base_url: impl Into<String>) -> Self {
        Self {
            generic: GenericOAuthProvider::new(codex_oauth_spec()),
            resolver: super::OAuthEndpointResolver::new(
                "OPENPROXY_CODEX_AUTH_BASE_URL",
                "https://auth.openai.com",
            )
            .with_custom_base(base_url),
        }
    }

    pub fn usercode_url(&self) -> String {
        std::env::var("OPENPROXY_CODEX_DEVICE_USERCODE_URL").unwrap_or_else(|_| {
            self.resolver
                .url_with_path("api/accounts/deviceauth/usercode")
        })
    }

    pub fn device_token_url(&self) -> String {
        std::env::var("OPENPROXY_CODEX_DEVICE_TOKEN_URL")
            .unwrap_or_else(|_| self.resolver.url_with_path("api/accounts/deviceauth/token"))
    }

    pub fn token_url(&self) -> String {
        std::env::var("OPENPROXY_CODEX_TOKEN_URL")
            .unwrap_or_else(|_| self.resolver.url_with_path("oauth/token"))
    }
}

impl Default for CodexOAuthProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl OAuthProvider for CodexOAuthProvider {
    crate::delegate_oauth_to_generic!(name, flow);

    async fn request_device_code(
        &self,
        upstream_client: &Arc<UpstreamClient>,
    ) -> Result<DeviceAuthorizationResponse> {
        let body = serde_json::json!({ "client_id": CLIENT_ID });
        let body_bytes =
            serde_json::to_vec(&body).map_err(|e| CoreError::Validation(e.to_string()))?;
        let mut req =
            UpstreamRequest::post_json(self.usercode_url(), bytes::Bytes::from(body_bytes))
                .with_accept_json();
        req.headers.insert(
            http::header::CONTENT_TYPE,
            http::HeaderValue::from_static("application/json"),
        );

        let (status, body) = super::call_oauth(upstream_client, req, "codex deviceauth").await?;

        if status.as_u16() == 404 {
            return Err(CoreError::Validation(
                "Device code login is not enabled for this account. Enable it in ChatGPT security settings.".into()
            ));
        }

        super::check_oauth_status(status, "codex", &body)?;

        let resp: UserCodeResp = serde_json::from_slice(&body)
            .map_err(|e| CoreError::Parse(format!("codex usercode parse: {e}")))?;

        let user_code = resp
            .user_code
            .or(resp.usercode)
            .ok_or_else(|| CoreError::Parse("codex usercode missing user_code".into()))?;

        let combined_code = format!("{}|{}", resp.device_auth_id, user_code);

        let interval = resp
            .interval
            .and_then(|v| {
                if let Some(i) = v.as_u64() {
                    Some(i)
                } else if let Some(s) = v.as_str() {
                    s.parse::<u64>().ok()
                } else {
                    None
                }
            })
            .unwrap_or(5);

        Ok(DeviceAuthorizationResponse {
            device_code: combined_code,
            user_code,
            verification_uri: VERIFICATION_URI.into(),
            verification_uri_complete: None,
            expires_in: Some(15 * 60),
            interval: Some(interval),
        })
    }

    async fn poll_device_token(
        &self,
        device_code: &str,
        upstream_client: &Arc<UpstreamClient>,
    ) -> Result<Option<TokenResponse>> {
        let Some((device_auth_id, user_code)) = device_code.split_once('|') else {
            return Err(CoreError::Validation(
                "Invalid codex composite device code".into(),
            ));
        };

        let body = serde_json::json!({
            "device_auth_id": device_auth_id,
            "user_code": user_code,
        });
        let body_bytes =
            serde_json::to_vec(&body).map_err(|e| CoreError::Validation(e.to_string()))?;
        let mut req =
            UpstreamRequest::post_json(self.device_token_url(), bytes::Bytes::from(body_bytes))
                .with_accept_json();
        req.headers.insert(
            http::header::CONTENT_TYPE,
            http::HeaderValue::from_static("application/json"),
        );

        let (status, body) = super::call_oauth(upstream_client, req, "codex poll").await?;

        if status.as_u16() == 403 || status.as_u16() == 404 {
            return Ok(None);
        }

        super::check_oauth_status(status, "codex", &body)?;

        let poll_resp: PollResp = serde_json::from_slice(&body)
            .map_err(|e| CoreError::Parse(format!("codex poll parse: {e}")))?;

        let params = vec![
            ("grant_type", "authorization_code"),
            ("client_id", CLIENT_ID),
            ("code", poll_resp.authorization_code.as_str()),
            ("code_verifier", poll_resp.code_verifier.as_str()),
            ("redirect_uri", REDIRECT_URI),
        ];

        let token_req = crate::oauth::util::post_form_request(self.token_url(), &params);

        let token: TokenResponse =
            super::call_oauth_json(upstream_client, token_req, "codex", "codex exchange").await?;

        Ok(Some(token))
    }

    async fn refresh_token(
        &self,
        refresh_token: &str,
        upstream_client: &Arc<UpstreamClient>,
        account_id: crate::ids::AccountId,
        db: crate::oauth::DbRef<'_>,
    ) -> Result<TokenResponse> {
        if !self.resolver.has_custom_base() {
            return self
                .generic
                .refresh_token(refresh_token, upstream_client, account_id, db)
                .await;
        }

        let params = [
            ("grant_type", "refresh_token"),
            ("client_id", CLIENT_ID),
            ("refresh_token", refresh_token),
        ];
        let mut req = crate::oauth::util::post_form_request(self.token_url(), &params);
        req.headers.insert(
            http::header::USER_AGENT,
            http::HeaderValue::from_str(&openproxy_adapters::adapters::codex::codex_user_agent())
                .unwrap_or_else(|_| http::HeaderValue::from_static("codex")),
        );

        let bytes =
            super::call_oauth_checked(upstream_client, req, "codex", "codex token refresh").await?;

        serde_json::from_slice(&bytes)
            .map_err(|e| CoreError::Parse(format!("codex token refresh parse: {e}")))
    }

    fn provider_specific_from_token(&self, token: &TokenResponse) -> Option<String> {
        let claims = token
            .id_token
            .as_deref()
            .and_then(openproxy_adapters::jwt::payload_json)?;
        let workspace_id = extract_workspace_id(&claims)?;
        serde_json::to_string(&CodexProviderMeta {
            workspace_id: Some(workspace_id),
        })
        .ok()
    }

    fn email_from_token(&self, token: &TokenResponse) -> Option<String> {
        super::extract_email_from_token(token)
    }
}

#[derive(Deserialize)]
struct UserCodeResp {
    device_auth_id: String,
    user_code: Option<String>,
    usercode: Option<String>,
    interval: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct PollResp {
    authorization_code: String,
    code_verifier: String,
}

fn extract_workspace_id(claims: &serde_json::Value) -> Option<String> {
    let keys = [
        "https://api.openai.com/auth.chatgpt_account_id/account_id",
        "chatgpt_account_id",
        "account_id",
    ];
    for key in keys {
        if let Some(value) = claims.get(key).and_then(|v| v.as_str())
            && !value.is_empty()
        {
            return Some(value.to_string());
        }
    }
    if let Some(auth) = claims.get("https://api.openai.com/auth") {
        if let Some(acc_id) = auth.get("chatgpt_account_id").and_then(|v| v.as_str())
            && !acc_id.is_empty()
        {
            return Some(acc_id.to_string());
        }
        if let Some(acc_id) = auth.get("account_id").and_then(|v| v.as_str())
            && !acc_id.is_empty()
        {
            return Some(acc_id.to_string());
        }
    }
    claims
        .get("https://api.openai.com/auth.chatgpt_account_id")
        .and_then(|v| v.get("account_id"))
        .and_then(|v| v.as_str())
        .filter(|v| !v.is_empty())
        .map(ToString::to_string)
}

#[cfg(test)]
#[path = "../../tests/unit/oauth__codex.rs"]
mod tests;
