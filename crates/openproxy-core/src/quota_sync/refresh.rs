//! `refresh_single_account_quota`: core per-account quota refresh with OAuth
//! token refresh retries, pool health evaluation and low-quota notifications.
//! Split from `quota_sync.rs` to keep each file under the LOC invariant.

use super::checkin::spawn_autoclaw_checkin;
use super::compute_low_quota_signal;

use crate::accounts;
use crate::admin;
use crate::ids::AccountId;
use crate::notifications;
use crate::oauth::{DbRef, OAuthProviderRegistry};
use crate::quota::AccountQuota;
use openproxy_adapters::upstream::UpstreamClient;
use openproxy_db::DbPool;
use openproxy_db::secrets::MasterKey;
use std::sync::Arc;

/// Decrypted credentials and metadata needed to refresh a single account's quota.
pub(crate) struct QuotaRefreshCredentials {
    pub(crate) provider_id: String,
    pub(crate) api_key: String,
    pub(crate) access_token: Option<String>,
    pub(crate) provider_specific: Option<String>,
}

/// Loads the account row in a single cached query and decrypts both the active
/// credential (`access_token_encrypted` or `api_key_encrypted`) and
/// `oauth_provider_specific` via `openproxy_db::accounts::decrypt_oauth_provider_specific`.
pub(crate) fn load_quota_refresh_credentials(
    conn: &rusqlite::Connection,
    account_id: AccountId,
    supported_providers: &[&str],
    master_key: &MasterKey,
) -> crate::error::Result<Option<QuotaRefreshCredentials>> {
    use rusqlite::OptionalExtension;

    let mut stmt = conn
        .prepare_cached(
            "SELECT provider_id, auth_type, oauth_provider_specific,                     access_token_encrypted, api_key_encrypted              FROM accounts WHERE id = ?1",
        )
        .map_err(openproxy_db::error::map_db_error)?;
    type QuotaAccountRow = (
        String,
        String,
        Option<String>,
        Option<Vec<u8>>,
        Option<Vec<u8>>,
    );
    let row: Option<QuotaAccountRow> = stmt
        .query_row(rusqlite::params![account_id.0], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        })
        .optional()
        .map_err(openproxy_db::error::map_db_error)?;

    let Some((provider_str, auth_type, provider_specific_raw, access_token_blob, api_key_blob)) =
        row
    else {
        return Err(crate::error::CoreError::AccountNotFound(account_id.0));
    };

    let supports_quota = supported_providers.contains(&provider_str.as_str())
        || (crate::minimax_checkin::is_minimax_provider(&provider_str)
            && supported_providers.contains(&"minimax"));
    if !supports_quota {
        return Ok(None);
    }

    let provider_specific = openproxy_db::accounts::decrypt_oauth_provider_specific(
        provider_specific_raw.as_deref(),
        master_key,
    );

    let (api_key, access_token) = if auth_type == "oauth" {
        let blob = access_token_blob.ok_or_else(|| {
            crate::error::CoreError::Validation(
                "account has no access token (not an OAuth account?)".into(),
            )
        })?;
        let t = master_key.decrypt(&blob)?;
        (String::new(), Some(t))
    } else {
        let blob = api_key_blob.ok_or_else(|| {
            crate::error::CoreError::Validation("account has no API key (OAuth account?)".into())
        })?;
        let k = master_key.decrypt(&blob)?;
        (k, None)
    };

    Ok(Some(QuotaRefreshCredentials {
        provider_id: provider_str,
        api_key,
        access_token,
        provider_specific,
    }))
}

/// Core logic to refresh a single account's quota, including OAuth token refresh retries
/// and low-quota notifications. Used by both the background daemon and the manual UI endpoint.
pub async fn refresh_single_account_quota(
    account_id: AccountId,
    db_pool: &Arc<DbPool>,
    master_key: &Arc<MasterKey>,
    supported_providers: &[&str],
    upstream_client: &Arc<UpstreamClient>,
    oauth_registry: &Arc<OAuthProviderRegistry>,
) -> crate::error::Result<Option<AccountQuota>> {
    let QuotaRefreshCredentials {
        provider_id: provider_id_str,
        api_key,
        access_token,
        provider_specific,
    } = {
        let db_pool = Arc::clone(db_pool);
        let master_key = Arc::clone(master_key);
        // Extract the strings to avoid cloning the whole slice into the move closure
        let supported_providers: Vec<String> = supported_providers
            .iter()
            .map(std::string::ToString::to_string)
            .collect();
        let res = tokio::task::spawn_blocking(move || {
            let r = db_pool.reader();
            let refs: Vec<&str> = supported_providers.iter().map(String::as_str).collect();
            load_quota_refresh_credentials(&r, account_id, &refs, master_key.as_ref())
        })
        .await
        .map_err(|e| crate::error::CoreError::Internal(e.to_string()))??;

        match res {
            Some(data) => data,
            None => return Ok(None),
        }
    };

    let active_proxy = crate::free_proxies::resolve_active_proxy(
        db_pool,
        &crate::ids::ProviderId::new(&provider_id_str),
        Some(account_id),
    )
    .await
    .unwrap_or(None);

    let q = admin::fetch_account_quota_with_proxy(
        &provider_id_str,
        upstream_client,
        &api_key,
        access_token.as_deref(),
        provider_specific.as_deref(),
        active_proxy.as_deref(),
    )
    .await;

    if provider_id_str == "zai" && access_token.is_some() {
        // The daily check-in runs after the token-refresh retry below, so it
        // always uses a live credential. See `spawn_autoclaw_checkin`.
    }

    if provider_id_str == "codex" && access_token.is_some() {
        let pool = Arc::clone(db_pool);
        let up = Arc::clone(upstream_client);
        let mk = Arc::clone(master_key);
        let tok = access_token.clone().unwrap_or_default();
        let prov_spec = provider_specific.clone();
        tokio::spawn(async move {
            let req = openproxy_adapters::adapters::codex::quota::build_codex_reset_credits_request(
                &tok,
                prov_spec.as_deref(),
            );
            let cancel = openproxy_adapters::CancellationToken::new();
            if let Ok(resp) = up
                .call(
                    req,
                    openproxy_adapters::upstream::TimeoutProfile::Chat,
                    cancel,
                )
                .await
                && resp.status.is_success()
                && let Ok(body) = resp.collect().await
                && let Ok(json) = serde_json::from_slice::<serde_json::Value>(&body)
                && let Ok((_, count)) =
                    openproxy_adapters::adapters::codex::quota::parse_codex_reset_credits(&json)
            {
                let _ = tokio::task::spawn_blocking(move || {
                    let w = pool.writer();
                    openproxy_db::accounts::update_codex_reset_credits(
                        &w,
                        mk.as_ref(),
                        account_id.0,
                        count,
                    )
                })
                .await;
            }
        });
    }

    let mut effective_token = access_token.clone();
    let mut effective_provider_specific = provider_specific;
    let q = if q.fetch_error.as_deref().is_some_and(|e| e.contains("401")) && access_token.is_some()
    {
        let refresh_result = {
            let db_pool = Arc::clone(db_pool);
            let master_key = Arc::clone(master_key);
            tokio::task::spawn_blocking(move || {
                let r = db_pool.reader();
                accounts::decrypt_refresh_token(&r, account_id, master_key.as_ref())
                    .ok()
                    .flatten()
            })
            .await
            .unwrap_or(None)
        };
        if let Some(refresh_token) = refresh_result
            && let Some(provider) = oauth_registry.get(&provider_id_str)
        {
            // Use the global coordinator to serialize refresh calls per-provider.
            // Providers like MiniMax (Auth0-backed) rotate refresh tokens on each
            // use; concurrent callers that bypass the coordinator burn the token
            // and get `invalid_grant`.
            match crate::oauth::TokenRefreshCoordinator::global()
                .refresh_and_store(crate::oauth::OAuthRefreshParams {
                    provider_id: &provider_id_str,
                    provider,
                    refresh_token: &refresh_token,
                    upstream_client,
                    account_id,
                    db: DbRef::Pool(db_pool.as_ref()),
                    master_key,
                    force: true,
                })
                .await
            {
                Ok(new_tokens) => {
                    effective_token = Some(new_tokens.access_token.clone());
                    let refreshed_specific = {
                        let db_pool = Arc::clone(db_pool);
                        let master_key = Arc::clone(master_key);
                        tokio::task::spawn_blocking(move || {
                            let r = db_pool.reader();
                            let raw: Option<String> = r
                                .query_row(
                                    "SELECT oauth_provider_specific FROM accounts WHERE id = ?1",
                                    rusqlite::params![account_id.0],
                                    |row| row.get(0),
                                )
                                .ok()
                                .flatten();
                            openproxy_db::accounts::decrypt_oauth_provider_specific(
                                raw.as_deref(),
                                master_key.as_ref(),
                            )
                        })
                        .await
                        .ok()
                        .flatten()
                    };
                    if refreshed_specific.is_some() {
                        effective_provider_specific = refreshed_specific;
                    }
                    // Retry quota fetch with the new access token and decrypted provider metadata
                    admin::fetch_account_quota_with_proxy(
                        &provider_id_str,
                        upstream_client,
                        &api_key,
                        Some(&new_tokens.access_token),
                        effective_provider_specific.as_deref(),
                        active_proxy.as_deref(),
                    )
                    .await
                }
                Err(e) => {
                    effective_token = None;
                    tracing::warn!(
                        account_id = account_id.0,
                        error = %e,
                        "on-demand oauth refresh failed during quota sync"
                    );
                    let db_pool = Arc::clone(db_pool);
                    let _ = tokio::task::spawn_blocking(move || {
                        let w = db_pool.writer();
                        let _ = crate::accounts::set_health(
                            &w,
                            account_id,
                            crate::accounts::HealthStatus::Unhealthy,
                        );
                    })
                    .await;
                    AccountQuota::with_error(format!(
                        "OAuth token expired and refresh failed: re-authentication required ({e})"
                    ))
                }
            }
        } else {
            effective_token = None;
            tracing::debug!(
                account_id = account_id.0,
                "401 but no refresh token available for on-demand refresh"
            );
            q
        }
    } else {
        q
    };

    let has_effective_token = effective_token.is_some();
    if provider_id_str == "zai"
        && let Some(token) = effective_token
    {
        spawn_autoclaw_checkin(
            account_id,
            db_pool,
            master_key,
            upstream_client,
            token,
            active_proxy.clone(),
            effective_provider_specific.as_deref().map(Box::from),
        );
    }

    {
        let db_pool = Arc::clone(db_pool);
        let q = q.clone();
        let res = tokio::task::spawn_blocking(move || {
            let w = db_pool.writer();
            admin::persist_account_quota(&w, account_id, &q)
        })
        .await
        .map_err(|e| crate::error::CoreError::Internal(e.to_string()))?;
        res?;
    }

    if crate::minimax_checkin::is_minimax_provider(&provider_id_str)
        && has_effective_token
        && q.fetch_error.is_none()
    {
        spawn_minimax_checkin(
            account_id,
            db_pool,
            master_key,
            upstream_client,
            oauth_registry,
            active_proxy.clone(),
            effective_provider_specific.as_deref(),
        );
    }

    if provider_id_str == "codebuddy"
        && let Some(limit) = q.session_limit
    {
        let used = q.session_used.unwrap_or(0);
        let balance = limit.saturating_sub(used).max(0);
        let db_pool_meta = Arc::clone(db_pool);
        let master_key_meta = Arc::clone(master_key);
        let _ = tokio::task::spawn_blocking(move || {
            let conn = db_pool_meta.writer();
            crate::oauth::codebuddy::update_codebuddy_credit_balance(
                &conn,
                account_id,
                balance,
                limit,
                master_key_meta.as_ref(),
            )
        })
        .await;
    }

    // prune "live-limited" sentinels only after a healthy fetch. `clear_for_account`
    // applies the `until_ts <= now` filter, so a `mark_limited` racing this refresh
    // is not wiped (docs/specs/antigravity-gaps-p2.md §4.4).
    let source_health = q.pools.as_deref().map(quota_pool_health);
    if let Some(health) = source_health {
        let db_pool_health = Arc::clone(db_pool);
        let _ = tokio::task::spawn_blocking(move || {
            let conn = db_pool_health.writer();
            accounts::set_health(&conn, account_id, health)
        })
        .await;
        if health == accounts::HealthStatus::Healthy {
            clear_live_limited_after_refresh(db_pool, account_id).await;
        }
    } else if q.fetch_error.is_none() {
        let db_pool_health = Arc::clone(db_pool);
        let _ = tokio::task::spawn_blocking(move || {
            let conn = db_pool_health.writer();
            let _ = accounts::set_health(&conn, account_id, accounts::HealthStatus::Healthy);
        })
        .await;
        clear_live_limited_after_refresh(db_pool, account_id).await;
    } else if q.fetch_error.as_deref().is_some_and(|e| {
        e.contains("401")
            || e.contains("Unauthorized")
            || e.contains("Authentication failed")
            || e.contains("402")
            || e.contains("Insufficient Balance")
            || e.contains("Payment Required")
            || e.contains("insufficient_quota")
    }) {
        let db_pool_health = Arc::clone(db_pool);
        let _ = tokio::task::spawn_blocking(move || {
            let conn = db_pool_health.writer();
            let _ = accounts::set_health(&conn, account_id, accounts::HealthStatus::Unhealthy);
        })
        .await;
    }

    if q.fetch_error.is_none() {
        let low = compute_low_quota_signal(&q);
        if let Some((scope, remaining, limit)) = low {
            let dedup_key = format!("{}:{}", notifications::CODE_QUOTA_LOW, account_id.0);
            let percent = if limit > 0 {
                ((remaining as f64) / (limit as f64) * 100.0).round() as u32
            } else {
                0
            };
            let payload = serde_json::json!({
                "code": notifications::CODE_QUOTA_LOW,
                "message": format!(
                    "Account {} on {} has low {} quota: {} remaining ({}%)",
                    account_id.0, provider_id_str, scope, remaining, percent,
                ),
                "provider_id": &provider_id_str,
                "details": {
                    "account_id": account_id.0,
                    "provider_id": &provider_id_str,
                    "scope": scope,
                    "remaining": remaining,
                    "limit": limit,
                    "percent": percent,
                },
            });
            let db_pool = Arc::clone(db_pool);
            let provider_id_str = provider_id_str.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let w = db_pool.writer();
                let _ = notifications::insert_and_broadcast(
                    &w,
                    notifications::KIND_SYSTEM,
                    &payload,
                    Some(&dedup_key),
                    Some(&provider_id_str),
                );
            })
            .await;
        }
    } else if let Some(ref err) = q.fetch_error {
        let dedup_key = format!(
            "{}:{}",
            notifications::CODE_QUOTA_FETCH_FAILED,
            account_id.0
        );
        let sanitized_err = openproxy_types::redaction::sanitize_error_message(err);
        let redacted_proxy = active_proxy
            .as_deref()
            .map(openproxy_types::redaction::redact_secrets);
        let payload = serde_json::json!({
            "code": notifications::CODE_QUOTA_FETCH_FAILED,
            "message": format!(
                "Account {} on {} quota fetch failed: {}",
                account_id.0, provider_id_str, sanitized_err,
            ),
            "provider_id": &provider_id_str,
            "details": {
                "account_id": account_id.0,
                "provider_id": &provider_id_str,
                "error": sanitized_err,
                "proxy_used": redacted_proxy,
            },
        });
        let db_pool_notif = Arc::clone(db_pool);
        let provider_id_notif = provider_id_str.clone();
        let _ = tokio::task::spawn_blocking(move || {
            let w = db_pool_notif.writer();
            let _ = notifications::insert_and_broadcast(
                &w,
                notifications::KIND_SYSTEM,
                &payload,
                Some(&dedup_key),
                Some(&provider_id_notif),
            );
        })
        .await;

        if active_proxy.is_some() {
            let is_proxy_err = err.contains("handshake")
                || err.contains("HTTP CONNECT")
                || err.contains("proxy connection error")
                || err.contains("Proxy")
                || err.contains("402");
            if is_proxy_err {
                let is_connect = err.contains("handshake")
                    || err.contains("connection error")
                    || err.contains("timeout");
                let _ = crate::free_proxies::report_proxy_failure(
                    db_pool,
                    &crate::ids::ProviderId::new(&provider_id_str),
                    Some(account_id),
                    is_connect,
                )
                .await;
            }
        }
    }

    Ok(Some(q))
}

/// Prune expired per-(account, model) "live-limited" rows. Split out so it can be
/// tested without the full `refresh_single_account_quota` machinery.
///
/// The writer guard is acquired and released entirely inside `spawn_blocking`: no
/// guard crosses an `.await` (AGENTS.md §4.3).
pub(crate) async fn clear_live_limited_after_refresh(db_pool: &Arc<DbPool>, account_id: AccountId) {
    let db_pool_for_clear = Arc::clone(db_pool);
    let _ = tokio::task::spawn_blocking(move || {
        let w = db_pool_for_clear.writer();
        if let Err(e) = openproxy_db::live_limited::clear_for_account(&w, account_id) {
            tracing::warn!(
                account_id = account_id.0,
                error = %e,
                "quota_sync: failed to clear live_limited_models for account"
            );
        }
    })
    .await;
}

pub(crate) fn quota_pool_health(
    pools: &[openproxy_types::quota::QuotaPool],
) -> accounts::HealthStatus {
    use openproxy_types::quota::QuotaPoolStatus;
    let usable_source = pools
        .iter()
        .any(|pool| pool.status == QuotaPoolStatus::Active && pool.fetch_error.is_none());
    let unreadable_source = pools.iter().any(|pool| {
        let is_missing_credential = pool.fetch_error.as_deref().is_some_and(|err| {
            err.contains("not configured")
                || err.contains("credential is missing")
                || err.contains("credential is not configured")
        });
        !is_missing_credential
            && (pool.status == QuotaPoolStatus::Unavailable || pool.fetch_error.is_some())
    });
    if usable_source || !unreadable_source {
        accounts::HealthStatus::Healthy
    } else {
        accounts::HealthStatus::Degraded
    }
}

/// Advisory daily gate for MiniMax check-in triggered from quota sync.
/// Returns `false` when `oauth_provider_specific` already records `last_checkin_date == today_utc`.
pub(crate) fn should_spawn_minimax_checkin(
    provider_specific: Option<&str>,
    today_utc: &str,
) -> bool {
    if let Some(raw) = provider_specific
        && let Ok(map) = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(raw)
        && map.get("last_checkin_date").and_then(|v| v.as_str()) == Some(today_utc)
    {
        return false;
    }
    true
}

fn spawn_minimax_checkin(
    account_id: AccountId,
    db_pool: &Arc<DbPool>,
    master_key: &Arc<MasterKey>,
    upstream_client: &Arc<UpstreamClient>,
    oauth_registry: &Arc<OAuthProviderRegistry>,
    proxy: Option<String>,
    provider_specific: Option<&str>,
) {
    let today_utc = chrono::Utc::now().format("%Y-%m-%d").to_string();
    if !should_spawn_minimax_checkin(provider_specific, &today_utc) {
        tracing::debug!(
            account_id = account_id.0,
            date = %today_utc,
            "minimax check-in already recorded for today; skipping background spawn"
        );
        return;
    }

    let pool = Arc::clone(db_pool);
    let up = Arc::clone(upstream_client);
    let mk = Arc::clone(master_key);
    let reg = Arc::clone(oauth_registry);
    tokio::spawn(async move {
        if let Err(e) = crate::minimax_checkin::run_account_checkin_with_proxy(
            &pool,
            &up,
            &mk,
            &reg,
            account_id,
            proxy.as_deref(),
            None,
        )
        .await
        {
            if crate::minimax_checkin::is_transient_5xx(&e) {
                tracing::debug!(
                    account_id = account_id.0,
                    error = %e,
                    "minimax check-in transient failure during quota refresh (cooldown applied)"
                );
            } else {
                tracing::warn!(
                    account_id = account_id.0,
                    error = %e,
                    "minimax check-in failed during quota refresh"
                );
            }
        }
    });
}
