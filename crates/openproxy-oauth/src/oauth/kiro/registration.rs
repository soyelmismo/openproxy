use dashmap::DashMap;
use openproxy_adapters::upstream::{UpstreamClient, UpstreamRequest};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use crate::error::{CoreError, Result};

pub const REGISTER_URL: &str = "https://oidc.us-east-1.amazonaws.com/client/register";
pub const DEVICE_AUTH_URL: &str = "https://oidc.us-east-1.amazonaws.com/device_authorization";
pub const TOKEN_URL: &str = "https://oidc.us-east-1.amazonaws.com/token";

pub fn kiro_oidc_base_url(region: Option<&str>) -> String {
    if let Ok(base) = std::env::var("OPENPROXY_KIRO_OIDC_BASE_URL")
        && !base.trim().is_empty()
    {
        return base.trim().trim_end_matches('/').to_string();
    }
    let raw_reg = region.filter(|r| !r.is_empty()).map_or_else(
        super::profiles::default_region,
        std::string::ToString::to_string,
    );
    let reg = super::profiles::sanitize_aws_region(&raw_reg);
    format!("https://oidc.{reg}.amazonaws.com")
}

pub fn kiro_register_url(region: Option<&str>) -> String {
    if let Ok(url) = std::env::var("OPENPROXY_KIRO_REGISTER_URL")
        && !url.trim().is_empty()
    {
        return url;
    }
    format!("{}/client/register", kiro_oidc_base_url(region))
}

pub fn kiro_device_auth_url(region: Option<&str>) -> String {
    if let Ok(url) = std::env::var("OPENPROXY_KIRO_DEVICE_AUTH_URL")
        && !url.trim().is_empty()
    {
        return url;
    }
    format!("{}/device_authorization", kiro_oidc_base_url(region))
}

pub fn kiro_token_url(region: Option<&str>) -> String {
    if let Ok(url) = std::env::var("OPENPROXY_KIRO_TOKEN_URL")
        && !url.trim().is_empty()
    {
        return url;
    }
    format!("{}/token", kiro_oidc_base_url(region))
}

pub fn kiro_social_token_url() -> String {
    std::env::var("OPENPROXY_KIRO_SOCIAL_TOKEN_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "https://prod.us-east-1.auth.desktop.kiro.dev/refreshToken".to_string())
}

pub const SCOPES: &[&str] = &[
    "codewhisperer:completions",
    "codewhisperer:analysis",
    "codewhisperer:conversations",
];

#[derive(Debug, Serialize)]
pub struct RegisterClientRequest {
    #[serde(rename = "clientName")]
    pub client_name: String,
    #[serde(rename = "clientType")]
    pub client_type: String,
    pub scopes: Vec<String>,
    #[serde(rename = "grantTypes")]
    pub grant_types: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct RegisterClientResponse {
    #[serde(rename = "clientId")]
    pub client_id: String,
    #[serde(rename = "clientSecret")]
    pub client_secret: String,
}

pub(crate) struct LastKiroClient {
    pub(crate) client_id: String,
    pub(crate) client_secret: String,
    pub(crate) stored_at: Instant,
}

pub const LAST_KIRO_CLIENT_TTL: Duration = Duration::from_mins(10);
pub const MAX_PENDING_KIRO_CLIENTS: usize = 256;

/// Bounded per-`device_code` (SHA-256 keyed) store for dynamically registered
/// Kiro OIDC clients so concurrent device-code flows never overwrite each other.
pub(crate) static PENDING_KIRO_CLIENTS: LazyLock<DashMap<String, LastKiroClient>> =
    LazyLock::new(DashMap::new);

fn prune_pending_kiro_clients() {
    PENDING_KIRO_CLIENTS.retain(|_, v| v.stored_at.elapsed() <= LAST_KIRO_CLIENT_TTL);
    while PENDING_KIRO_CLIENTS.len() >= MAX_PENDING_KIRO_CLIENTS {
        let oldest_key = PENDING_KIRO_CLIENTS
            .iter()
            .min_by_key(|entry| entry.value().stored_at)
            .map(|entry| entry.key().clone());
        let Some(k) = oldest_key else {
            break;
        };
        PENDING_KIRO_CLIENTS.remove(&k);
    }
}

pub(crate) fn store_client_for_device(device_code: &str, client_id: String, client_secret: String) {
    prune_pending_kiro_clients();
    let key = crate::oauth::tickets::device_code_hash(device_code);
    PENDING_KIRO_CLIENTS.insert(
        key,
        LastKiroClient {
            client_id,
            client_secret,
            stored_at: Instant::now(),
        },
    );
}

pub fn peek_client_for_device(device_code: &str) -> Option<(String, String)> {
    let key = crate::oauth::tickets::device_code_hash(device_code);
    let entry = PENDING_KIRO_CLIENTS.get(&key)?;
    if entry.stored_at.elapsed() > LAST_KIRO_CLIENT_TTL {
        drop(entry);
        PENDING_KIRO_CLIENTS.remove(&key);
        return None;
    }
    Some((entry.client_id.clone(), entry.client_secret.clone()))
}

pub fn take_client_for_device(device_code: &str) -> Option<(String, String)> {
    let key = crate::oauth::tickets::device_code_hash(device_code);
    let (_, entry) = PENDING_KIRO_CLIENTS.remove(&key)?;
    if entry.stored_at.elapsed() > LAST_KIRO_CLIENT_TTL {
        return None;
    }
    Some((entry.client_id, entry.client_secret))
}

/// Legacy helper returning and removing the most recently registered non-expired
/// Kiro OIDC client (for callers that do not pass `device_code`).
pub fn take_last_client() -> Option<(String, String)> {
    PENDING_KIRO_CLIENTS.retain(|_, v| v.stored_at.elapsed() <= LAST_KIRO_CLIENT_TTL);
    let newest_key = PENDING_KIRO_CLIENTS
        .iter()
        .max_by_key(|entry| entry.value().stored_at)
        .map(|entry| entry.key().clone())?;
    let (_, entry) = PENDING_KIRO_CLIENTS.remove(&newest_key)?;
    Some((entry.client_id, entry.client_secret))
}

/// Legacy helper peeking the most recently registered non-expired Kiro OIDC client.
pub fn peek_last_client() -> Option<(String, String)> {
    PENDING_KIRO_CLIENTS.retain(|_, v| v.stored_at.elapsed() <= LAST_KIRO_CLIENT_TTL);
    PENDING_KIRO_CLIENTS
        .iter()
        .max_by_key(|entry| entry.value().stored_at)
        .map(|entry| (entry.client_id.clone(), entry.client_secret.clone()))
}

pub(crate) async fn register_oidc_client(
    upstream_client: &Arc<UpstreamClient>,
    region: Option<&str>,
) -> Result<(String, String)> {
    let register_body = serde_json::to_vec(&RegisterClientRequest {
        client_name: "openproxy-kiro".into(),
        client_type: "public".into(),
        scopes: SCOPES
            .iter()
            .map(std::string::ToString::to_string)
            .collect(),
        grant_types: vec![
            "urn:ietf:params:oauth:grant-type:device_code".into(),
            "refresh_token".into(),
        ],
    })
    .map_err(|e| CoreError::Parse(format!("kiro register serialize: {e}")))?;
    let register_url = kiro_register_url(region);
    let register_req = UpstreamRequest::post_json(&register_url, bytes::Bytes::from(register_body));

    let client: RegisterClientResponse = crate::oauth::call_oauth_json(
        upstream_client,
        register_req,
        "kiro",
        "kiro client register",
    )
    .await?;

    Ok((client.client_id, client.client_secret))
}
