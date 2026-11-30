use openproxy_adapters::upstream::{UpstreamClient, UpstreamRequest};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};
use zeroize::Zeroize;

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

impl LastKiroClient {
    fn into_credentials(mut self) -> (String, String) {
        (
            std::mem::take(&mut self.client_id),
            std::mem::take(&mut self.client_secret),
        )
    }
}

impl Drop for LastKiroClient {
    fn drop(&mut self) {
        self.client_secret.zeroize();
    }
}

pub const LAST_KIRO_CLIENT_TTL: Duration = Duration::from_mins(10);
pub const MAX_PENDING_KIRO_CLIENTS: usize = 256;

/// Bounded per-`device_code` (raw SHA-256 digest keyed) store for dynamically registered
/// Kiro OIDC clients so concurrent device-code flows never overwrite each other.
pub(crate) static PENDING_KIRO_CLIENTS: LazyLock<
    parking_lot::Mutex<HashMap<[u8; 32], LastKiroClient>>,
> = LazyLock::new(|| parking_lot::Mutex::new(HashMap::new()));

fn device_code_digest(device_code: &str) -> [u8; 32] {
    Sha256::digest(device_code.as_bytes()).into()
}

fn retain_fresh_kiro_clients_locked(map: &mut HashMap<[u8; 32], LastKiroClient>) {
    let before = map.len();
    map.retain(|_, v| v.stored_at.elapsed() <= LAST_KIRO_CLIENT_TTL);
    if map.len() < before || (map.capacity() > map.len().saturating_mul(4) && map.capacity() > 32) {
        map.shrink_to_fit();
    }
}

fn prune_pending_kiro_clients_locked(map: &mut HashMap<[u8; 32], LastKiroClient>) {
    retain_fresh_kiro_clients_locked(map);
    while map.len() >= MAX_PENDING_KIRO_CLIENTS {
        let Some(oldest_key) = map.iter().min_by_key(|(_, v)| v.stored_at).map(|(k, _)| *k) else {
            break;
        };
        map.remove(&oldest_key);
    }
}

pub(crate) fn store_client_for_device(device_code: &str, client_id: String, client_secret: String) {
    let key = device_code_digest(device_code);
    let mut map = PENDING_KIRO_CLIENTS.lock();
    prune_pending_kiro_clients_locked(&mut map);
    map.insert(
        key,
        LastKiroClient {
            client_id,
            client_secret,
            stored_at: Instant::now(),
        },
    );
}

pub fn peek_client_for_device(device_code: &str) -> Option<(String, String)> {
    let key = device_code_digest(device_code);
    let mut map = PENDING_KIRO_CLIENTS.lock();
    if map.get(&key)?.stored_at.elapsed() > LAST_KIRO_CLIENT_TTL {
        map.remove(&key);
        return None;
    }
    map.get(&key)
        .map(|entry| (entry.client_id.clone(), entry.client_secret.clone()))
}

pub fn take_client_for_device(device_code: &str) -> Option<(String, String)> {
    let key = device_code_digest(device_code);
    let entry = PENDING_KIRO_CLIENTS.lock().remove(&key)?;
    if entry.stored_at.elapsed() > LAST_KIRO_CLIENT_TTL {
        return None;
    }
    Some(entry.into_credentials())
}

/// Legacy helper returning and removing the most recently registered non-expired
/// Kiro OIDC client (for callers that do not pass `device_code`).
pub fn take_last_client() -> Option<(String, String)> {
    let mut map = PENDING_KIRO_CLIENTS.lock();
    retain_fresh_kiro_clients_locked(&mut map);
    let newest_key = map
        .iter()
        .max_by_key(|(_, v)| v.stored_at)
        .map(|(k, _)| *k)?;
    let entry = map.remove(&newest_key)?;
    Some(entry.into_credentials())
}

/// Legacy helper peeking the most recently registered non-expired Kiro OIDC client.
pub fn peek_last_client() -> Option<(String, String)> {
    let mut map = PENDING_KIRO_CLIENTS.lock();
    retain_fresh_kiro_clients_locked(&mut map);
    map.iter()
        .max_by_key(|(_, v)| v.stored_at)
        .map(|(_, entry)| (entry.client_id.clone(), entry.client_secret.clone()))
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
