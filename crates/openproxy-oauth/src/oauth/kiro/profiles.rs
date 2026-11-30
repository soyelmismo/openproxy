use openproxy_adapters::upstream::{
    CancellationToken, TimeoutProfile, UpstreamClient, UpstreamRequest,
};
use openproxy_db::accounts::oauth::{
    decrypt_oauth_provider_specific, encrypt_oauth_provider_specific,
};
use openproxy_db::secrets::MasterKey;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::sync::{Arc, OnceLock};

use crate::error::{CoreError, Result};
use crate::ids::AccountId;

pub const DEFAULT_REGION: &str = "us-east-1";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KiroProviderMeta {
    pub client_id: String,
    pub client_secret: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_arn: Option<String>,
    #[serde(default = "default_region")]
    pub region: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_method: Option<String>,
}

impl Default for KiroProviderMeta {
    fn default() -> Self {
        Self {
            client_id: String::new(),
            client_secret: String::new(),
            profile_arn: None,
            region: default_region(),
            auth_method: None,
        }
    }
}

pub(crate) fn default_region() -> String {
    std::env::var("OPENPROXY_KIRO_REGION")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("AWS_REGION")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_else(|| DEFAULT_REGION.to_string())
}

/// Strict AWS region identifier validator (`[a-z0-9-]`, 1..=32 chars, no leading/trailing `-`).
/// Prevents URL authority/path/fragment injection when interpolating regions into AWS hostnames.
pub fn is_valid_aws_region(region: &str) -> bool {
    let bytes = region.as_bytes();
    if bytes.is_empty() || bytes.len() > 32 {
        return false;
    }
    if bytes[0] == b'-' || bytes[bytes.len() - 1] == b'-' {
        return false;
    }
    bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

/// Returns `region` if it passes [`is_valid_aws_region`], otherwise falls back to [`DEFAULT_REGION`].
pub fn sanitize_aws_region(region: &str) -> &str {
    if is_valid_aws_region(region) {
        region
    } else {
        DEFAULT_REGION
    }
}

pub fn kiro_codewhisperer_host(region: &str) -> String {
    if let Ok(host) = std::env::var("OPENPROXY_KIRO_HOST")
        && !host.trim().is_empty()
    {
        return host.trim().trim_end_matches('/').to_string();
    }
    let region = sanitize_aws_region(region);
    if region == "us-east-1" {
        "https://codewhisperer.us-east-1.amazonaws.com".to_string()
    } else {
        format!("https://q.{region}.amazonaws.com")
    }
}

pub(crate) async fn list_available_profiles(
    upstream: &Arc<UpstreamClient>,
    access_token: &str,
    region: &str,
) -> Result<Option<String>> {
    let region = if region.is_empty() {
        "us-east-1"
    } else {
        region
    };
    let host = kiro_codewhisperer_host(region);
    let url = format!("{host}/");

    let body = serde_json::json!({ "maxResults": 10 });
    let body_bytes = serde_json::to_vec(&body)
        .map_err(|e| CoreError::Parse(format!("kiro listAvailableProfiles serialize: {e}")))?;

    let mut req = UpstreamRequest::post_json(&url, bytes::Bytes::from(body_bytes))
        .with_bearer(access_token)
        .with_accept_json();
    req.headers.insert(
        http::header::HeaderName::from_static("content-type"),
        http::HeaderValue::from_static("application/x-amz-json-1.0"),
    );
    req.headers.insert(
        http::header::HeaderName::from_static("x-amz-target"),
        http::HeaderValue::from_static("AmazonCodeWhispererService.ListAvailableProfiles"),
    );
    req.headers.insert(
        http::header::HeaderName::from_static("x-amz-user-agent"),
        http::HeaderValue::from_static("aws-sdk-js/3.0.0 kiro/0.1"),
    );
    req.is_streaming = false;

    let cancel = CancellationToken::new();
    let resp = upstream
        .call(req, TimeoutProfile::OAuth, cancel)
        .await
        .map_err(|e| CoreError::UpstreamConnection(format!("kiro listAvailableProfiles: {e}")))?;

    if !resp.status.is_success() {
        let status = resp.status.as_u16();
        let body_str =
            String::from_utf8_lossy(&resp.collect().await.unwrap_or_default()).to_string();
        if status == 403
            || body_str.contains("Builder ID")
            || body_str.contains("AccessDeniedException")
        {
            tracing::info!(
                "Kiro profile ARN discovery returned AccessDenied (likely Builder ID account); proceeding without profile ARN"
            );
            return Ok(None);
        }
        return Err(CoreError::upstream_error(
            status,
            "kiro",
            "<post_exchange>",
            body_str,
            false,
        ));
    }

    let body_bytes = resp.collect().await.map_err(|e| {
        CoreError::UpstreamConnection(format!("kiro listAvailableProfiles read: {e}"))
    })?;

    let value: serde_json::Value = serde_json::from_slice(&body_bytes)
        .map_err(|e| CoreError::Parse(format!("kiro listAvailableProfiles parse: {e}")))?;

    let arn = value
        .get("profiles")
        .and_then(|v| v.as_array())
        .and_then(|arr| {
            arr.iter()
                .find(|p| {
                    p.get("arn")
                        .or_else(|| p.get("profileArn"))
                        .and_then(|v| v.as_str())
                        .is_some_and(|s| s.contains(&format!(":{region}:")))
                })
                .or_else(|| arr.first())
        })
        .and_then(|p| {
            p.get("arn")
                .or_else(|| p.get("profileArn"))
                .and_then(|v| v.as_str())
        })
        .map(std::string::ToString::to_string);

    Ok(arn)
}

/// Process-wide master key, resolved once. The service runs with
/// `OPENPROXY_MASTER_KEY` set; without it, sealed blobs cannot be read and
/// sealed writes are refused.
pub(crate) fn master_key() -> Option<MasterKey> {
    static KEY: OnceLock<Option<MasterKey>> = OnceLock::new();
    KEY.get_or_init(|| MasterKey::from_env().ok()).clone()
}

/// Parse the stored `oauth_provider_specific` value into [`KiroProviderMeta`].
///
/// The column is MasterKey-sealed (audit H-8/H-10): decrypt first, fail
/// closed. Kiro's own writers stored plaintext JSON until the seal landed, and
/// a plaintext row written at runtime is only adopted into a sealed blob at
/// boot, so plaintext JSON stays a tolerated legacy fallback. A value that
/// neither decrypts nor parses as JSON reads as "no metadata" (default),
/// mirroring [`decrypt_oauth_provider_specific`] semantics — never trust the
/// raw bytes.
pub(crate) fn parse_kiro_provider_specific(
    raw: Option<&str>,
    master_key: Option<&MasterKey>,
) -> Result<KiroProviderMeta> {
    if let Some(mk) = master_key
        && let Some(decrypted) = decrypt_oauth_provider_specific(raw, mk)
    {
        return serde_json::from_str(&decrypted)
            .map_err(|e| CoreError::Parse(format!("kiro meta parse: {e}")));
    }
    match raw {
        Some(s) if s.trim_start().starts_with('{') => serde_json::from_str(s)
            .map_err(|e| CoreError::Parse(format!("kiro meta parse (legacy plaintext): {e}"))),
        _ => Ok(KiroProviderMeta::default()),
    }
}

/// Serialize and store the Kiro meta, sealing the blob.
///
/// Without a master key the write is REFUSED: a plaintext write would leak
/// the fields and destroy the existing seal on the row (the same column
/// carries no credential, but other readers are fail-closed and would lose
/// the metadata until the next boot adoption).
pub(crate) fn store_kiro_provider_specific(
    conn: &Connection,
    account_id: AccountId,
    meta: &KiroProviderMeta,
    master_key: Option<&MasterKey>,
) -> Result<()> {
    let Some(mk) = master_key else {
        return Err(CoreError::Internal(
            "kiro meta write refused: no master key available (writing would break the sealed blob)"
                .into(),
        ));
    };
    let json = serde_json::to_string(meta)
        .map_err(|e| CoreError::Internal(format!("kiro meta serialize: {e}")))?;
    let sealed = encrypt_oauth_provider_specific(&json, mk)?;
    conn.execute(
        "UPDATE accounts SET oauth_provider_specific = ?1 WHERE id = ?2",
        params![sealed, account_id.0],
    )
    .map_err(|e| CoreError::Database {
        message: format!("kiro meta write for account {}: {e}", account_id.0),
        source: Some(std::sync::Arc::new(e)),
    })?;
    Ok(())
}

pub fn read_profile_meta(
    conn: &Connection,
    account_id: AccountId,
) -> Result<Option<KiroProviderMeta>> {
    read_profile_meta_with_key(conn, account_id, None)
}

pub fn read_profile_meta_with_key(
    conn: &Connection,
    account_id: AccountId,
    explicit_master_key: Option<&MasterKey>,
) -> Result<Option<KiroProviderMeta>> {
    let raw: Option<Option<String>> = conn
        .query_row(
            "SELECT oauth_provider_specific FROM accounts WHERE id = ?1",
            params![account_id.0],
            |r| r.get::<_, Option<String>>(0),
        )
        .optional()
        .map_err(|e| CoreError::Database {
            message: format!("read kiro meta for account {}: {}", account_id.0, e),
            source: Some(std::sync::Arc::new(e)),
        })?;
    let Some(Some(raw)) = raw else {
        return Ok(Some(KiroProviderMeta::default()));
    };
    if raw.is_empty() {
        return Ok(Some(KiroProviderMeta::default()));
    }
    let env_key;
    let effective_key = match explicit_master_key {
        Some(mk) => Some(mk),
        None => {
            env_key = master_key();
            env_key.as_ref()
        }
    };
    let mut meta = parse_kiro_provider_specific(Some(&raw), effective_key)?;
    meta.region = sanitize_aws_region(&meta.region).to_string();
    Ok(Some(meta))
}
