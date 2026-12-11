//! MiniMax Coding OAuth 2.0 provider (Device Authorization Grant + PKCE).
//!
//! Implements RFC 8628 with SHA256 PKCE against MiniMax's public OAuth endpoints:
//! - Device Authorization: `https://account.minimax.io/oauth2/device/code` (Global) / `.cn` (China)
//! - Token & Refresh: `https://account.minimax.io/oauth2/token`
//! - Matrix Client attribution: first-party signed headers (`x-signature`, `yy`, `x-timestamp`)
//! - Daily Check-in & Quota synchronization.

pub mod checkin;
pub mod identity;
pub mod matrix;
pub mod md5;

pub use identity::{
    resolve_membership_info, resolve_membership_info_with_proxy, resolve_user_identity,
    resolve_user_identity_with_proxy,
};

#[cfg(test)]
#[path = "../../../tests/unit/oauth__minimax__tests.rs"]
mod tests;

use std::collections::HashMap;
use std::sync::{Arc, LazyLock};
use std::time::Instant;
use zeroize::Zeroize;

use self::matrix::MiniMaxRegion;
use crate::error::{CoreError, Result};
use crate::ids::AccountId;
use crate::oauth::generic::{code_challenge_s256, generate_code_verifier};
use crate::oauth::{DbRef, DeviceAuthorizationResponse, OAuthFlow, OAuthProvider, TokenResponse};
use openproxy_adapters::upstream::UpstreamClient;
use openproxy_db::secrets::MasterKey;
use serde::{Deserialize, Serialize};

pub const CLIENT_ID: &str = "mcode-public";
pub const SCOPE: &str = "agent.default";
pub const AUDIENCE: &str = "agent-backend";
pub const DEVICE_GRANT_TYPE: &str = "urn:ietf:params:oauth:grant-type:device_code";

const MAX_PENDING_AUTH: usize = 256;
const PENDING_AUTH_TTL_SECS: u64 = 600;

struct PendingDeviceAuth {
    verifier: String,
    user_code: String,
    paired_key: Option<String>,
    created_at: Instant,
    region: MiniMaxRegion,
    uses_user_code: bool,
}

impl Drop for PendingDeviceAuth {
    fn drop(&mut self) {
        self.verifier.zeroize();
    }
}

static PENDING_AUTH: LazyLock<parking_lot::Mutex<HashMap<String, PendingDeviceAuth>>> =
    LazyLock::new(|| parking_lot::Mutex::new(HashMap::new()));

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct MiniMaxAccountMeta {
    pub real_user_id: Option<String>,
    pub op_group_id: Option<String>,
    pub region: Option<String>,
    pub token_plan_tier: Option<String>,
    pub last_checkin_date: Option<String>,
    pub streak_days: Option<u8>,
    #[serde(default)]
    pub credit_balance: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
}

#[derive(Clone, Default)]
pub struct MiniMaxOAuthProvider;

impl MiniMaxOAuthProvider {
    pub fn new() -> Self {
        Self
    }
}

impl OAuthProvider for MiniMaxOAuthProvider {
    fn name(&self) -> &'static str {
        "minimax"
    }

    fn aliases(&self) -> &'static [&'static str] {
        &["minimax-coding", "minimax-managed", "minimax-cn"]
    }

    fn flow(&self) -> OAuthFlow {
        OAuthFlow::DeviceCode
    }

    async fn request_device_code(
        &self,
        upstream_client: &Arc<UpstreamClient>,
    ) -> Result<DeviceAuthorizationResponse> {
        clean_expired_pending_auth();

        let region = resolve_default_region();
        let endpoint = format!("{}/oauth2/device/code", region.resolved_account_origin());

        let verifier = generate_code_verifier();
        let challenge = code_challenge_s256(&verifier);

        let params = [
            ("client_id", CLIENT_ID),
            ("scope", SCOPE),
            ("audience", AUDIENCE),
            ("code_challenge", challenge.as_str()),
            ("code_challenge_method", "S256"),
        ];

        let mut req = crate::oauth::util::post_form_request(&endpoint, &params).with_accept_json();
        req.headers.insert(
            http::header::USER_AGENT,
            http::HeaderValue::from_static("MiniMaxCode"),
        );

        let json: serde_json::Value = crate::oauth::call_oauth_json(
            upstream_client,
            req,
            "minimax",
            "minimax device code request",
        )
        .await?;

        let user_code = json
            .get("user_code")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| CoreError::Parse("minimax device auth missing user_code".into()))?
            .to_string();

        let standard_device_code = json
            .get("device_code")
            .and_then(serde_json::Value::as_str)
            .map(std::string::ToString::to_string);

        let is_user_code_polling = standard_device_code.is_none();
        let device_code = standard_device_code.unwrap_or_else(|| user_code.clone());

        let verification_uri = json
            .get("verification_uri")
            .or_else(|| json.get("verification_url"))
            .and_then(serde_json::Value::as_str)
            .map_or_else(
                || region.resolved_account_origin(),
                std::string::ToString::to_string,
            );

        let verification_uri_complete = json
            .get("verification_uri_complete")
            .and_then(serde_json::Value::as_str)
            .map(|s| {
                if !s.contains("client_surface") {
                    let sep = if s.contains('?') { '&' } else { '?' };
                    format!("{s}{sep}client_surface=tui&download_source=mcode-internal")
                } else {
                    s.to_string()
                }
            })
            .or_else(|| {
                Some(build_complete_verification_uri(
                    &verification_uri,
                    &user_code,
                ))
            });

        let expires_in = json
            .get("expires_in")
            .or_else(|| json.get("expired_in"))
            .and_then(serde_json::Value::as_u64)
            .or(Some(300));

        let interval = json
            .get("interval")
            .and_then(serde_json::Value::as_u64)
            .or(Some(5));

        {
            let mut map = PENDING_AUTH.lock();
            clean_expired_pending_auth_locked(&mut map);
            let needed = if device_code == user_code { 1 } else { 2 };
            while map.len() + needed > MAX_PENDING_AUTH {
                let Some(oldest_key) = map
                    .iter()
                    .min_by_key(|(_, v)| v.created_at)
                    .map(|(k, _)| k.clone())
                else {
                    break;
                };
                if let Some(removed) = map.remove(&oldest_key)
                    && let Some(paired) = &removed.paired_key
                {
                    map.remove(paired);
                }
            }

            let now = Instant::now();
            if device_code == user_code {
                map.insert(
                    device_code.clone(),
                    PendingDeviceAuth {
                        verifier,
                        user_code: user_code.clone(),
                        paired_key: None,
                        created_at: now,
                        region,
                        uses_user_code: true,
                    },
                );
            } else {
                map.insert(
                    device_code.clone(),
                    PendingDeviceAuth {
                        verifier: verifier.clone(),
                        user_code: user_code.clone(),
                        paired_key: Some(user_code.clone()),
                        created_at: now,
                        region,
                        uses_user_code: is_user_code_polling,
                    },
                );

                // polling may key on user_code instead
                map.insert(
                    user_code.clone(),
                    PendingDeviceAuth {
                        verifier,
                        user_code: user_code.clone(),
                        paired_key: Some(device_code.clone()),
                        created_at: now,
                        region,
                        uses_user_code: true,
                    },
                );
            }
        }

        Ok(DeviceAuthorizationResponse {
            device_code,
            user_code,
            verification_uri,
            verification_uri_complete,
            expires_in,
            interval,
        })
    }

    async fn poll_device_token(
        &self,
        device_code: &str,
        upstream_client: &Arc<UpstreamClient>,
    ) -> Result<Option<TokenResponse>> {
        let (verifier, region, uses_user_code, user_code_val) = {
            let map = PENDING_AUTH.lock();
            map.get(device_code).map_or_else(
                || {
                    let is_uc = device_code.contains('-') && device_code.len() <= 12;
                    (
                        String::new(),
                        resolve_default_region(),
                        is_uc,
                        device_code.to_string(),
                    )
                },
                |entry| {
                    (
                        entry.verifier.clone(),
                        entry.region,
                        entry.uses_user_code,
                        entry.user_code.clone(),
                    )
                },
            )
        };

        let endpoint = format!("{}/oauth2/token", region.resolved_account_origin());
        let code_key = if uses_user_code {
            "user_code"
        } else {
            "device_code"
        };
        let code_val = if uses_user_code && !user_code_val.is_empty() {
            user_code_val.as_str()
        } else {
            device_code
        };

        let (status, body_bytes) =
            poll_token_request(upstream_client, &endpoint, code_key, code_val, &verifier).await?;

        // 400 invalid_request: retry with the other parameter key
        let (status, body_bytes) = if status.as_u16() == 400 {
            if let Ok(err_json) = serde_json::from_slice::<serde_json::Value>(&body_bytes) {
                let error = err_json.get("error").and_then(serde_json::Value::as_str);
                if error == Some("invalid_request") {
                    let alt_key = if code_key == "user_code" {
                        "device_code"
                    } else {
                        "user_code"
                    };
                    poll_token_request(upstream_client, &endpoint, alt_key, code_val, &verifier)
                        .await?
                } else {
                    (status, body_bytes)
                }
            } else {
                (status, body_bytes)
            }
        } else {
            (status, body_bytes)
        };

        // 400 / 428 is the standard pending response
        if let Some(outcome) =
            crate::oauth::util::classify_rfc8628_poll_response(status, &body_bytes, "MiniMax")
        {
            return outcome;
        }
        if status.as_u16() == 400 || status.as_u16() == 428 {
            if let Ok(err_json) = serde_json::from_slice::<serde_json::Value>(&body_bytes) {
                let poll_status = err_json.get("status").and_then(serde_json::Value::as_str);
                if matches!(poll_status, Some("pending" | "slow_down")) {
                    return Ok(None);
                }
                if let Some(st @ ("denied" | "access_denied" | "expired" | "expired_token")) =
                    poll_status
                {
                    return Err(CoreError::Validation(format!(
                        "MiniMax device authorization {st}"
                    )));
                }
            }
            return Ok(None);
        }

        if !status.is_success() {
            let err_str = String::from_utf8_lossy(&body_bytes).to_string();
            return Err(CoreError::upstream_error(
                status.as_u16(),
                "minimax",
                "<oauth_device_poll>",
                err_str,
                false,
            ));
        }

        let json: serde_json::Value = serde_json::from_slice(&body_bytes)
            .map_err(|e| CoreError::Parse(format!("minimax token parse: {e}")))?;

        if let Some(error) = json.get("error").and_then(serde_json::Value::as_str) {
            if error == "authorization_pending" || error == "slow_down" {
                return Ok(None);
            }
            return Err(CoreError::Validation(format!(
                "MiniMax device authorization failed: {error}"
            )));
        }

        let token: TokenResponse = serde_json::from_value(json)
            .map_err(|e| CoreError::Parse(format!("minimax token response parse: {e}")))?;

        {
            let mut map = PENDING_AUTH.lock();
            if let Some(removed) = map.remove(device_code)
                && let Some(paired) = &removed.paired_key
            {
                map.remove(paired);
            }
            if map.capacity() > map.len().saturating_mul(4) && map.capacity() > 32 {
                map.shrink_to_fit();
            }
        }
        Ok(Some(token))
    }

    async fn refresh_token(
        &self,
        refresh_token: &str,
        upstream_client: &Arc<UpstreamClient>,
        account_id: AccountId,
        db: DbRef<'_>,
    ) -> Result<TokenResponse> {
        refresh_minimax_token_inner(refresh_token, upstream_client, account_id, db, None).await
    }

    fn email_from_token(&self, token: &TokenResponse) -> Option<String> {
        openproxy_adapters::jwt::payload_json(&token.access_token).and_then(|claims| {
            claims
                .get("email")
                .or_else(|| claims.get("user_email"))
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(std::string::ToString::to_string)
        })
    }

    async fn refresh_token_with_key(
        &self,
        refresh_token: &str,
        upstream_client: &Arc<UpstreamClient>,
        account_id: AccountId,
        db: DbRef<'_>,
        master_key: Option<&MasterKey>,
    ) -> Result<TokenResponse> {
        refresh_minimax_token_inner(
            refresh_token,
            upstream_client,
            account_id,
            db,
            master_key.cloned(),
        )
        .await
    }
    fn provider_specific_from_token(&self, token: &TokenResponse) -> Option<String> {
        let region = resolve_default_region();
        let real_user_id =
            openproxy_adapters::jwt::payload_json(&token.access_token).and_then(|claims| {
                claims
                    .get("sub")
                    .or_else(|| claims.get("account_id"))
                    .or_else(|| claims.get("user_id"))
                    .and_then(serde_json::Value::as_str)
                    .map(std::string::ToString::to_string)
            });
        let email = self.email_from_token(token);

        let meta = MiniMaxAccountMeta {
            real_user_id,
            op_group_id: None,
            region: Some(match region {
                MiniMaxRegion::Global => "en".into(),
                MiniMaxRegion::China => "cn".into(),
            }),
            token_plan_tier: None,
            last_checkin_date: None,
            streak_days: None,
            credit_balance: None,
            email,
        };

        serde_json::to_string(&meta).ok()
    }

    async fn post_exchange(
        &self,
        account_id: AccountId,
        db_pool: &Arc<openproxy_db::DbPool>,
        master_key: &MasterKey,
        upstream: &Arc<UpstreamClient>,
    ) -> Result<()> {
        let (access_token, mut current_meta) = {
            let pool = Arc::clone(db_pool);
            let key = master_key.clone();
            tokio::task::spawn_blocking(move || -> Result<(String, MiniMaxAccountMeta)> {
                let conn = pool.reader();
                let token = crate::accounts::decrypt_access_token(&conn, account_id, &key)?;
                let meta = openproxy_db::accounts::read_provider_meta::<MiniMaxAccountMeta>(
                    &conn,
                    Some(&key),
                    account_id.0,
                )?
                .unwrap_or_default();

                Ok((token, meta))
            })
            .await
            .map_err(|e| CoreError::Internal(format!("spawn failed: {e}")))??
        };

        let region = current_meta
            .region
            .as_deref()
            .map_or_else(resolve_default_region, MiniMaxRegion::parse_str);

        // user identity first
        let identity = resolve_user_identity(upstream, &access_token, region).await;

        let real_user_id = current_meta
            .real_user_id
            .clone()
            .or(identity.real_user_id.clone())
            .unwrap_or_else(|| "0".into());
        current_meta.real_user_id = Some(real_user_id.clone());

        if let Some(ref em) = identity.email {
            current_meta.email = Some(em.clone());
        }

        // checkin immediately so claimed points count toward the next read
        match checkin::execute_daily_checkin(upstream, &access_token, &real_user_id, region).await {
            Ok(summary) => {
                tracing::info!(
                    account_id = account_id.0,
                    streak = summary.streak_days,
                    points = summary.points_claimed,
                    claimed_today = summary.claimed_today,
                    "MiniMax post_exchange checkin: {}",
                    summary.message
                );
                current_meta.streak_days = Some(summary.streak_days);
                if summary.claimed_today {
                    current_meta.last_checkin_date =
                        Some(chrono::Utc::now().format("%Y-%m-%d").to_string());
                }
            }
            Err(e) => {
                tracing::warn!(
                    account_id = account_id.0,
                    error = %e,
                    "MiniMax post_exchange checkin failed"
                );
            }
        }

        // workspace tier and credits after checkin
        if let Some((op_group_id, tier, credits)) =
            resolve_membership_info(upstream, &access_token, &real_user_id, region).await
        {
            current_meta.op_group_id = Some(op_group_id);
            if tier.is_some() {
                current_meta.token_plan_tier = tier;
            }
            if credits.is_some() {
                current_meta.credit_balance = credits;
            }
        }

        // persist metadata, email and display label
        let meta_json = serde_json::to_string(&current_meta)
            .map_err(|e| CoreError::Parse(format!("serialize meta: {e}")))?;

        let final_email = current_meta.email.clone();
        let display_label = identity.display_label();
        let final_label = if display_label.is_empty() {
            format!("MiniMax User {real_user_id}")
        } else {
            display_label
        };

        let key = master_key.clone();
        db_pool
            .spawn_write_with_timeout(
                openproxy_db::conn::ADMIN_LOCK_TIMEOUT,
                "minimax post_exchange",
            move |conn| {
                let encrypted_meta =
                    openproxy_db::accounts::encrypt_oauth_provider_specific(&meta_json, &key)?;
                conn.execute(
                    "UPDATE accounts SET oauth_provider_specific = ?1, email = COALESCE(?2, email), \
                     label = COALESCE(NULLIF(label, ''), ?3) WHERE id = ?4",
                    rusqlite::params![encrypted_meta, final_email, final_label, account_id.0],
                )
                .map_err(openproxy_db::error::map_db_error_ctx(
                    "update provider_specific + label",
                ))?;
                Ok(())
            },
        )
        .await?;

        Ok(())
    }
}

fn resolve_default_region() -> MiniMaxRegion {
    std::env::var("MINIMAX_REGION")
        .or_else(|_| std::env::var("MINIMAX_OAUTH_REGION"))
        .map_or(MiniMaxRegion::Global, |s| MiniMaxRegion::parse_str(&s))
}

fn clean_expired_pending_auth() {
    let mut map = PENDING_AUTH.lock();
    clean_expired_pending_auth_locked(&mut map);
}

fn clean_expired_pending_auth_locked(map: &mut HashMap<String, PendingDeviceAuth>) {
    let before = map.len();
    map.retain(|_, val| val.created_at.elapsed().as_secs() < PENDING_AUTH_TTL_SECS);
    if map.len() < before || (map.capacity() > map.len().saturating_mul(4) && map.capacity() > 32) {
        map.shrink_to_fit();
    }
}

pub fn build_complete_verification_uri(base_uri: &str, user_code: &str) -> String {
    let sep = if base_uri.contains('?') { '&' } else { '?' };
    format!(
        "{base_uri}{sep}user_code={user_code}&client_surface=tui&download_source=mcode-internal"
    )
}

async fn poll_token_request(
    upstream_client: &Arc<UpstreamClient>,
    endpoint: &str,
    code_key: &str,
    code_val: &str,
    verifier: &str,
) -> Result<(http::StatusCode, Vec<u8>)> {
    let params = [
        ("grant_type", DEVICE_GRANT_TYPE),
        (code_key, code_val),
        ("client_id", CLIENT_ID),
        ("code_verifier", verifier),
    ];
    let mut req = crate::oauth::util::post_form_request(endpoint, &params).with_accept_json();
    req.headers.insert(
        http::header::USER_AGENT,
        http::HeaderValue::from_static("MiniMaxCode"),
    );

    let (status, body_bytes) =
        crate::oauth::call_oauth(upstream_client, req, "minimax device poll").await?;

    Ok((status, body_bytes.to_vec()))
}

async fn refresh_minimax_token_inner(
    refresh_token: &str,
    upstream_client: &Arc<UpstreamClient>,
    account_id: AccountId,
    db: DbRef<'_>,
    master_key: Option<openproxy_db::secrets::MasterKey>,
) -> Result<TokenResponse> {
    let region = db
        .with_read_conn_async(move |conn| {
            openproxy_db::accounts::read_provider_meta::<MiniMaxAccountMeta>(
                conn,
                master_key.as_ref(),
                account_id.0,
            )
        })
        .await?
        .and_then(|meta| meta.region)
        .map_or_else(resolve_default_region, |r| MiniMaxRegion::parse_str(&r));

    let endpoint = format!("{}/oauth2/token", region.resolved_account_origin());

    let params = [
        ("grant_type", "refresh_token"),
        ("refresh_token", refresh_token),
        ("client_id", CLIENT_ID),
        ("scope", SCOPE),
        ("audience", AUDIENCE),
    ];

    let mut req = crate::oauth::util::post_form_request(&endpoint, &params).with_accept_json();
    req.headers.insert(
        http::header::USER_AGENT,
        http::HeaderValue::from_static("MiniMaxCode"),
    );

    crate::oauth::call_oauth_json(upstream_client, req, "minimax", "minimax token refresh").await
}
