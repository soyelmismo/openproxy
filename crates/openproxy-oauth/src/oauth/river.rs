//! River AI (River Pilot plan) OAuth provider.
//!
//! River publishes RFC 8414 metadata at
//! `https://services.river.ai/.well-known/oauth-authorization-server/river-pilot`
//! (discovered from the issuer via path insertion). The flow is Authorization
//! Code with PKCE (S256), a public client (`client_id = "river-pilot"`, no
//! secret) and a loopback callback the service allowlists only at the exact
//! path `http://127.0.0.1:<port>/auth/callback` on the literal `127.0.0.1`
//! host. Tokens are form-encoded at `/oauth/token`; refresh uses the standard
//! `refresh_token` grant with the same public client.

use crate::error::{CoreError, Result};
use crate::ids::AccountId;
use crate::oauth::generic::{code_challenge_s256, generate_code_verifier, urlencoded_string};
use crate::oauth::{DbRef, OAuthFlow, OAuthProvider, TokenResponse, call_oauth_checked};
use openproxy_adapters::adapters::river::river_user_agent;
use openproxy_adapters::upstream::{UpstreamClient, UpstreamRequest};
use std::sync::Arc;

pub const RIVER_PROVIDER: &str = "river-pilot";
pub const RIVER_DEFAULT_BASE_URL: &str = "https://services.river.ai/river-pilot";
pub const RIVER_AUTHORIZE_PATH: &str = "/oauth/authorize";
pub const RIVER_TOKEN_PATH: &str = "/oauth/token";
pub const RIVER_REVOKE_PATH: &str = "/oauth/revoke";
pub const RIVER_CLIENT_ID: &str = "river-pilot";
pub const RIVER_CALLBACK_PATH: &str = "/auth/callback";
/// Where the signed-in account reads and answers its data-sharing state.
pub const RIVER_SHARING_PATH: &str = "/v1/account/sharing";

#[derive(Clone)]
pub struct RiverOAuthProvider {
    resolver: super::OAuthEndpointResolver,
}

impl RiverOAuthProvider {
    pub fn new() -> Self {
        Self {
            resolver: super::OAuthEndpointResolver::new(
                "OPENPROXY_RIVER_OAUTH_BASE_URL",
                RIVER_DEFAULT_BASE_URL,
            ),
        }
    }

    pub fn with_base_url(base_url: impl Into<String>) -> Self {
        Self {
            resolver: super::OAuthEndpointResolver::new(
                "OPENPROXY_RIVER_OAUTH_BASE_URL",
                RIVER_DEFAULT_BASE_URL,
            )
            .with_custom_base(base_url),
        }
    }

    pub fn authorize_url(&self) -> String {
        self.resolver.url_with_path(RIVER_AUTHORIZE_PATH)
    }

    pub fn token_url(&self) -> String {
        self.resolver.url_with_path(RIVER_TOKEN_PATH)
    }

    fn client_id(&self) -> String {
        std::env::var("OPENPROXY_RIVER_CLIENT_ID")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| RIVER_CLIENT_ID.to_string())
    }

    async fn token_request(
        &self,
        upstream_client: &Arc<UpstreamClient>,
        purpose: &str,
        params: &[(&str, &str)],
    ) -> Result<TokenResponse> {
        let url = self.token_url();
        let body = urlencoded_string(params);
        let mut req = UpstreamRequest::post_json(url, bytes::Bytes::from(body));
        req.headers.insert(
            http::header::CONTENT_TYPE,
            http::HeaderValue::from_static("application/x-www-form-urlencoded"),
        );
        if let Ok(value) = http::HeaderValue::from_str(&river_user_agent()) {
            req.headers.insert(http::header::USER_AGENT, value);
        }
        let op_name = format!("river {purpose}");
        let body = call_oauth_checked(upstream_client, req, RIVER_PROVIDER, &op_name).await?;
        serde_json::from_slice::<TokenResponse>(&body)
            .map_err(|e| CoreError::Parse(format!("river token response parse: {e}")))
    }
}

impl Default for RiverOAuthProvider {
    fn default() -> Self {
        Self::new()
    }
}

/// River names each session after the computer that made or renewed it: its
/// metadata offers token exchange, and the token endpoint refuses a sign-in
/// or refresh without `device_name` ("device_name is required for outside
/// River Pilot sign-in"). The native client sends the short hostname, the
/// hostname up to its first dot.
pub fn river_device_name() -> String {
    let raw = std::fs::read_to_string("/etc/hostname")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| std::env::var("HOSTNAME").ok().filter(|s| !s.trim().is_empty()))
        .or_else(|| std::env::var("COMPUTERNAME").ok().filter(|s| !s.trim().is_empty()));
    raw.map_or_else(
        || "openproxy".to_string(),
        |name| {
            let trimmed = name.trim();
            trimmed
                .split_once('.')
                .map_or(trimmed, |(short, _)| short)
                .to_string()
        },
    )
}

/// River allowlists only `http://127.0.0.1:<port>/auth/callback`. The server
/// hands every provider its dashboard callback; keep the port and replace
/// scheme-host-path with the single loopback form River accepts.
pub fn river_loopback_redirect(server_redirect_uri: &str) -> String {
    let port = server_redirect_uri
        .split_once("://")
        .map(|(_, rest)| rest)
        .and_then(|rest| rest.split_once('/').map(|(host, _)| host).or(Some(rest)))
        .and_then(|host| host.rsplit_once(':').map(|(_, port)| port))
        .filter(|port| !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()))
        .unwrap_or("8787");
    format!("http://127.0.0.1:{port}{RIVER_CALLBACK_PATH}")
}

impl OAuthProvider for RiverOAuthProvider {
    fn name(&self) -> &str {
        RIVER_PROVIDER
    }

    fn flow(&self) -> OAuthFlow {
        OAuthFlow::AuthorizationCodePkce
    }

    fn sharing_url(&self) -> Option<String> {
        Some(self.resolver.url_with_path(RIVER_SHARING_PATH))
    }

    fn build_auth_url(
        &self,
        redirect_uri: &str,
    ) -> impl std::future::Future<Output = Result<(String, String, String, String)>> + Send {
        let code_verifier = generate_code_verifier();
        let code_challenge = code_challenge_s256(&code_verifier);
        let client_id = self.client_id();
        let effective_redirect = river_loopback_redirect(redirect_uri);

        let state_bytes: [u8; 16] = rand::random();
        let state = openproxy_types::to_hex_lower(&state_bytes);

        let params = [
            ("response_type", "code"),
            ("client_id", client_id.as_str()),
            ("redirect_uri", effective_redirect.as_str()),
            ("code_challenge", code_challenge.as_str()),
            ("code_challenge_method", "S256"),
            ("state", state.as_str()),
        ];
        let url = format!("{}?{}", self.authorize_url(), urlencoded_string(&params));

        std::future::ready(Ok((url, code_verifier, effective_redirect, state)))
    }

    async fn exchange_code(
        &self,
        code: &str,
        code_verifier: &str,
        upstream_client: &Arc<UpstreamClient>,
        redirect_uri: &str,
    ) -> Result<TokenResponse> {
        let (actual_code, _) = crate::oauth::util::parse_oauth_callback_input(code);
        let client_id = self.client_id();
        let device = river_device_name();
        let params = [
            ("grant_type", "authorization_code"),
            ("code", actual_code.as_str()),
            ("client_id", client_id.as_str()),
            ("code_verifier", code_verifier),
            ("redirect_uri", redirect_uri),
            ("device_name", device.as_str()),
        ];
        self.token_request(upstream_client, "token exchange", &params)
            .await
    }

    async fn refresh_token(
        &self,
        refresh_token: &str,
        upstream_client: &Arc<UpstreamClient>,
        _account_id: AccountId,
        _db: DbRef<'_>,
    ) -> Result<TokenResponse> {
        let client_id = self.client_id();
        let device = river_device_name();
        let params = [
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("client_id", client_id.as_str()),
            ("device_name", device.as_str()),
        ];
        self.token_request(upstream_client, "token refresh", &params)
            .await
    }

    fn email_from_token(&self, token: &TokenResponse) -> Option<String> {
        super::extract_email_from_token(token)
    }
}

#[cfg(test)]
#[path = "../../tests/unit/oauth__river.rs"]
mod tests;
