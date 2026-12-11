//! Background daemon and runner for MiniMax daily check-in (signin rewards).

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

use crate::accounts;
use crate::error::{CoreError, Result};
use crate::ids::{AccountId, ProviderId};
use crate::oauth::minimax::MiniMaxAccountMeta;
use crate::oauth::minimax::checkin::{self, DailyCheckinSummary};
use crate::oauth::minimax::identity::MiniMaxIdentity;
use crate::oauth::minimax::matrix::MiniMaxRegion;
use crate::oauth::{DbRef, OAuthProviderRegistry, OAuthRefreshParams, TokenRefreshCoordinator};
use openproxy_adapters::upstream::UpstreamClient;
use openproxy_db::DbPool;
use openproxy_db::secrets::MasterKey;

pub const MINIMAX_PROVIDERS: [&str; 4] =
    ["minimax", "minimax-coding", "minimax-managed", "minimax-cn"];
const DEFAULT_CHECKIN_INTERVAL_SECS: u64 = 14_400; // 4 hours
const INTER_ACCOUNT_DELAY_MS: u64 = 500;
const TRANSIENT_RETRY_BACKOFF_MS: u64 = 500;

/// Returns `true` when `id` is a MiniMax provider or alias.
pub fn is_minimax_provider(id: &str) -> bool {
    MINIMAX_PROVIDERS.contains(&id)
}

static INFLIGHT_LOCKS: OnceLock<std::sync::Mutex<HashMap<i64, Arc<tokio::sync::Mutex<()>>>>> =
    OnceLock::new();

fn account_inflight_lock(account_id: AccountId) -> Arc<tokio::sync::Mutex<()>> {
    let map_mutex = INFLIGHT_LOCKS.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    let mut guard = map_mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    Arc::clone(
        guard
            .entry(account_id.0)
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
    )
}

/// Starts the background scheduler for MiniMax daily checkins.
pub fn start_checkin_scheduler(
    db_pool: Arc<DbPool>,
    upstream_client: Arc<UpstreamClient>,
    master_key: Arc<MasterKey>,
    oauth_provider_registry: Arc<OAuthProviderRegistry>,
) -> Option<CancellationToken> {
    let cancel = CancellationToken::new();
    let token = cancel.clone();

    tokio::spawn(async move {
        run_checkin_scheduler(
            db_pool,
            upstream_client,
            master_key,
            oauth_provider_registry,
            token,
        )
        .await;
    });

    Some(cancel)
}

pub(crate) use crate::scheduler::run_periodic_scheduler as run_periodic_checkin_scheduler;

/// Asynchronous runner for the MiniMax daily check-in scheduler.
pub async fn run_checkin_scheduler(
    db_pool: Arc<DbPool>,
    upstream_client: Arc<UpstreamClient>,
    master_key: Arc<MasterKey>,
    oauth_provider_registry: Arc<OAuthProviderRegistry>,
    cancel: CancellationToken,
) {
    run_periodic_checkin_scheduler(
        "MiniMaxCheckin",
        45,
        DEFAULT_CHECKIN_INTERVAL_SECS,
        cancel,
        move |c| {
            let db_pool = Arc::clone(&db_pool);
            let upstream_client = Arc::clone(&upstream_client);
            let master_key = Arc::clone(&master_key);
            let oauth_provider_registry = Arc::clone(&oauth_provider_registry);
            async move {
                run_checkin_cycle_with_cancel(
                    &db_pool,
                    &upstream_client,
                    &master_key,
                    &oauth_provider_registry,
                    Some(&c),
                )
                .await;
            }
        },
    )
    .await;
}

/// Runs a single sweep over all MiniMax accounts and claims checkin for those not yet claimed today.
pub async fn run_checkin_cycle(
    db_pool: &Arc<DbPool>,
    upstream_client: &Arc<UpstreamClient>,
    master_key: &Arc<MasterKey>,
    oauth_provider_registry: &Arc<OAuthProviderRegistry>,
) {
    run_checkin_cycle_with_cancel(
        db_pool,
        upstream_client,
        master_key,
        oauth_provider_registry,
        None,
    )
    .await;
}

/// Runs a single sweep over all MiniMax accounts and claims checkin for those not yet claimed today,
/// with cooperative cancellation checking between accounts.
pub async fn run_checkin_cycle_with_cancel(
    db_pool: &Arc<DbPool>,
    upstream_client: &Arc<UpstreamClient>,
    master_key: &Arc<MasterKey>,
    oauth_provider_registry: &Arc<OAuthProviderRegistry>,
    cancel: Option<&CancellationToken>,
) {
    let today = chrono::Utc::now().format("%Y-%m-%d").to_string();

    let accounts_to_check = {
        let pool = Arc::clone(db_pool);
        let key = Arc::clone(master_key);
        let today_clone = today.clone();
        match tokio::task::spawn_blocking(move || {
            let conn = pool.reader();
            let mut list = Vec::new();
            for pid_str in &MINIMAX_PROVIDERS {
                let pid = ProviderId::new(*pid_str);
                match accounts::list(&conn, Some(&pid), &key) {
                    Ok(accs) => {
                        for acc in accs {
                            if acc.auth_type.as_ref() != "oauth" {
                                continue;
                            }

                            let meta = acc
                                .oauth_provider_specific
                                .as_deref()
                                .and_then(|r| serde_json::from_str::<MiniMaxAccountMeta>(r).ok())
                                .unwrap_or_default();

                            let not_checked_in_today =
                                meta.last_checkin_date.as_deref() != Some(today_clone.as_str());
                            let needs_enrichment = meta.credit_balance.is_none()
                                || meta.real_user_id.is_none()
                                || acc.label.as_deref().unwrap_or("").trim().is_empty();

                            if not_checked_in_today || needs_enrichment {
                                list.push(acc.id);
                            }
                        }
                    }
                    Err(e) => {
                        tracing::warn!(
                            provider_id = *pid_str,
                            error = %e,
                            "[MiniMaxCheckin] Failed to list accounts"
                        );
                    }
                }
            }
            list
        })
        .await
        {
            Ok(list) => list,
            Err(e) => {
                tracing::warn!(
                    error = %e,
                    "[MiniMaxCheckin] Account listing task failed"
                );
                Vec::new()
            }
        }
    };

    for (idx, account_id) in accounts_to_check.iter().copied().enumerate() {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            tracing::info!("[MiniMaxCheckin] Cycle cancelled between accounts");
            break;
        }

        match run_account_checkin(
            db_pool,
            upstream_client,
            master_key,
            oauth_provider_registry,
            account_id,
        )
        .await
        {
            Ok(summary) => {
                tracing::info!(
                    account_id = account_id.0,
                    points = summary.points_claimed,
                    streak = summary.streak_days,
                    claimed_today = summary.claimed_today,
                    "[MiniMaxCheckin] {}",
                    summary.message
                );
            }
            Err(e) => {
                tracing::warn!(
                    account_id = account_id.0,
                    error = %e,
                    "[MiniMaxCheckin] Failed checkin"
                );
            }
        }

        if idx + 1 < accounts_to_check.len() {
            if let Some(c) = cancel {
                tokio::select! {
                    biased;
                    () = c.cancelled() => {
                        tracing::info!("[MiniMaxCheckin] Cycle cancelled during inter-account delay");
                        break;
                    }
                    () = tokio::time::sleep(Duration::from_millis(INTER_ACCOUNT_DELAY_MS)) => {}
                }
            } else {
                tokio::time::sleep(Duration::from_millis(INTER_ACCOUNT_DELAY_MS)).await;
            }
        }
    }
}

struct LoadedAccountState {
    provider_id: String,
    access_token: String,
    refresh_token: Option<String>,
    expires_at: Option<String>,
    meta: MiniMaxAccountMeta,
}

async fn load_account_state(
    db_pool: &Arc<DbPool>,
    master_key: &Arc<MasterKey>,
    account_id: AccountId,
) -> Result<LoadedAccountState> {
    let pool = Arc::clone(db_pool);
    let key = Arc::clone(master_key);
    tokio::task::spawn_blocking(move || -> Result<LoadedAccountState> {
        let conn = pool.reader();
        let account = accounts::get(&conn, account_id, &key)?
            .ok_or(CoreError::AccountNotFound(account_id.0))?;
        let access_token = accounts::decrypt_access_token(&conn, account_id, &key)?;
        let refresh_token = accounts::decrypt_refresh_token(&conn, account_id, &key)
            .ok()
            .flatten();
        let meta = openproxy_db::accounts::read_provider_meta::<MiniMaxAccountMeta>(
            &conn,
            Some(&key),
            account_id.0,
        )?
        .unwrap_or_default();

        Ok(LoadedAccountState {
            provider_id: account.provider_id.0,
            access_token,
            refresh_token,
            expires_at: account.expires_at.map(|b| b.to_string()),
            meta,
        })
    })
    .await
    .map_err(|e| CoreError::Internal(format!("spawn failed: {e}")))?
}

fn default_region_for_provider(provider_id: &str) -> MiniMaxRegion {
    if provider_id.eq_ignore_ascii_case("minimax-cn") {
        MiniMaxRegion::China
    } else {
        MiniMaxRegion::Global
    }
}

fn user_id_from_jwt(access_token: &str) -> Option<String> {
    openproxy_adapters::jwt::payload_json(access_token).and_then(|claims| {
        claims
            .get("sub")
            .or_else(|| claims.get("account_id"))
            .or_else(|| claims.get("user_id"))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
    })
}

fn is_auth_error(err: &CoreError) -> bool {
    match err {
        CoreError::UpstreamError { status, .. } => matches!(*status, 401 | 403),
        CoreError::Auth(_) => true,
        _ => {
            let msg = err.to_string();
            msg.contains("401") || msg.contains("Unauthorized")
        }
    }
}

fn is_transient_5xx(err: &CoreError) -> bool {
    match err {
        CoreError::UpstreamError { status, .. } => (500..600).contains(status),
        CoreError::UpstreamConnection(_) => true,
        _ => false,
    }
}

struct RefreshDeps<'a> {
    db_pool: &'a Arc<DbPool>,
    upstream_client: &'a Arc<UpstreamClient>,
    master_key: &'a Arc<MasterKey>,
    oauth_registry: &'a Arc<OAuthProviderRegistry>,
}

async fn try_refresh_access_token(
    deps: &RefreshDeps<'_>,
    account_id: AccountId,
    provider_id: &str,
    refresh_token: Option<&str>,
    force: bool,
) -> Option<String> {
    let refresh_token = refresh_token?;
    let provider = deps.oauth_registry.get(provider_id)?;
    match TokenRefreshCoordinator::global()
        .refresh_and_store(OAuthRefreshParams {
            provider_id,
            provider,
            refresh_token,
            upstream_client: deps.upstream_client,
            account_id,
            db: DbRef::Pool(deps.db_pool.as_ref()),
            master_key: deps.master_key.as_ref(),
            force,
        })
        .await
    {
        Ok(tokens) => Some(tokens.access_token),
        Err(e) => {
            tracing::warn!(
                account_id = account_id.0,
                provider_id,
                error = %e,
                "[MiniMaxCheckin] oauth token refresh failed"
            );
            None
        }
    }
}

/// Derives the best non-empty account display label, prioritizing email, then a
/// non-generic display name, then `MiniMax User {user_id}`.
pub fn resolve_display_label(
    email: Option<&str>,
    identity: &MiniMaxIdentity,
    user_id: &str,
) -> String {
    if let Some(em) = email.map(str::trim).filter(|s| !s.is_empty()) {
        return em.to_string();
    }
    if let Some(name) = identity
        .display_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("MiniMax User"))
    {
        return name.to_string();
    }
    format!("MiniMax User {user_id}")
}

/// Persists MiniMax check-in and identity/membership fields atomically inside an
/// `unchecked_transaction()`, merging into the existing `oauth_provider_specific`
/// JSON map so OAuth credentials and unrelated keys are preserved.
pub(crate) fn persist_minimax_checkin(
    db_pool: &DbPool,
    master_key: &MasterKey,
    account_id: AccountId,
    meta: &MiniMaxAccountMeta,
    summary: Option<&DailyCheckinSummary>,
    final_email: Option<&str>,
    final_label: &str,
) -> Result<()> {
    let conn = db_pool
        .try_writer_for(openproxy_db::conn::ADMIN_LOCK_TIMEOUT)
        .ok_or_else(|| CoreError::Internal("writer timeout".into()))?;
    let tx = conn
        .unchecked_transaction()
        .map_err(openproxy_db::error::map_db_error)?;

    let row: Option<String> = tx
        .query_row(
            "SELECT oauth_provider_specific FROM accounts WHERE id = ?1",
            rusqlite::params![account_id.0],
            |r| r.get(0),
        )
        .ok()
        .flatten();

    let mut map = match row.as_deref() {
        Some(raw_enc) => {
            let plain =
                openproxy_db::accounts::decrypt_oauth_provider_specific(Some(raw_enc), master_key);
            match plain.as_deref().and_then(|p| {
                serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(p).ok()
            }) {
                Some(existing) => existing,
                None => {
                    tracing::error!(
                        account_id = account_id.0,
                        "minimax check-in metadata not persisted: existing oauth_provider_specific is unreadable"
                    );
                    return Ok(());
                }
            }
        }
        None => serde_json::Map::new(),
    };

    if let Some(ref uid) = meta.real_user_id {
        map.insert(
            "real_user_id".to_string(),
            serde_json::Value::String(uid.clone()),
        );
    }
    if let Some(ref em) = meta.email {
        map.insert("email".to_string(), serde_json::Value::String(em.clone()));
    }
    if let Some(ref gid) = meta.op_group_id {
        map.insert(
            "op_group_id".to_string(),
            serde_json::Value::String(gid.clone()),
        );
    }
    if let Some(ref tier) = meta.token_plan_tier {
        map.insert(
            "token_plan_tier".to_string(),
            serde_json::Value::String(tier.clone()),
        );
    }
    if let Some(ref credits) = meta.credit_balance {
        map.insert(
            "credit_balance".to_string(),
            serde_json::Value::String(credits.clone()),
        );
    }
    if let Some(sum) = summary {
        map.insert(
            "streak_days".to_string(),
            serde_json::Value::Number(sum.streak_days.into()),
        );
        if sum.claimed_today {
            let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
            map.insert(
                "last_checkin_date".to_string(),
                serde_json::Value::String(today),
            );
        }
    }

    let updated_json = serde_json::to_string(&map).map_err(|e| CoreError::Parse(e.to_string()))?;
    let encrypted_meta =
        openproxy_db::accounts::encrypt_oauth_provider_specific(&updated_json, master_key)?;
    tx.execute(
        "UPDATE accounts SET oauth_provider_specific = ?1, email = COALESCE(?2, email), \
         label = COALESCE(NULLIF(label, ''), ?3) WHERE id = ?4",
        rusqlite::params![encrypted_meta, final_email, final_label, account_id.0],
    )
    .map_err(openproxy_db::error::map_db_error_ctx(
        "update minimax provider_specific + label",
    ))?;
    tx.commit().map_err(openproxy_db::error::map_db_error)?;
    Ok(())
}

/// Executes daily checkin on a single account and updates metadata.
pub async fn run_account_checkin(
    db_pool: &Arc<DbPool>,
    upstream_client: &Arc<UpstreamClient>,
    master_key: &Arc<MasterKey>,
    oauth_provider_registry: &Arc<OAuthProviderRegistry>,
    account_id: AccountId,
) -> Result<DailyCheckinSummary> {
    run_account_checkin_with_proxy(
        db_pool,
        upstream_client,
        master_key,
        oauth_provider_registry,
        account_id,
        None,
    )
    .await
}

/// Executes daily checkin on a single account with an optional pre-resolved proxy URL.
pub async fn run_account_checkin_with_proxy(
    db_pool: &Arc<DbPool>,
    upstream_client: &Arc<UpstreamClient>,
    master_key: &Arc<MasterKey>,
    oauth_provider_registry: &Arc<OAuthProviderRegistry>,
    account_id: AccountId,
    proxy_override: Option<&str>,
) -> Result<DailyCheckinSummary> {
    let inflight = account_inflight_lock(account_id);
    let _guard = inflight.lock().await;

    let LoadedAccountState {
        provider_id,
        mut access_token,
        refresh_token,
        expires_at,
        mut meta,
    } = load_account_state(db_pool, master_key, account_id).await?;

    let proxy_url = match proxy_override {
        Some(p) => Some(p.to_string()),
        None => crate::free_proxies::resolve_active_proxy(
            db_pool,
            &ProviderId::new(&provider_id),
            Some(account_id),
        )
        .await
        .unwrap_or(None),
    };

    let mut refreshed_already = false;
    if crate::oauth::pipeline_token_needs_refresh(
        expires_at.as_deref(),
        Some(access_token.as_str()),
        &provider_id,
    ) && let Some(fresh) = try_refresh_access_token(
        &RefreshDeps {
            db_pool,
            upstream_client,
            master_key,
            oauth_registry: oauth_provider_registry,
        },
        account_id,
        &provider_id,
        refresh_token.as_deref(),
        false,
    )
    .await
    {
        access_token = fresh;
        refreshed_already = true;
    }

    let default_region = default_region_for_provider(&provider_id);
    let region = meta
        .region
        .as_deref()
        .map_or(default_region, MiniMaxRegion::parse_str);

    let mut identity = crate::oauth::minimax::resolve_user_identity_with_proxy(
        upstream_client,
        &access_token,
        region,
        proxy_url.as_deref(),
    )
    .await;

    if meta
        .real_user_id
        .as_deref()
        .is_none_or(|s| s.trim().is_empty())
    {
        meta.real_user_id = identity
            .real_user_id
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| user_id_from_jwt(&access_token));
    }

    if meta
        .real_user_id
        .as_deref()
        .is_none_or(|s| s.trim().is_empty())
        && !refreshed_already
        && let Some(fresh) = try_refresh_access_token(
            &RefreshDeps {
                db_pool,
                upstream_client,
                master_key,
                oauth_registry: oauth_provider_registry,
            },
            account_id,
            &provider_id,
            refresh_token.as_deref(),
            true,
        )
        .await
    {
        access_token = fresh;
        refreshed_already = true;
        identity = crate::oauth::minimax::resolve_user_identity_with_proxy(
            upstream_client,
            &access_token,
            region,
            proxy_url.as_deref(),
        )
        .await;
        meta.real_user_id = identity
            .real_user_id
            .clone()
            .filter(|s| !s.trim().is_empty())
            .or_else(|| user_id_from_jwt(&access_token));
    }

    let Some(real_user_id) = meta
        .real_user_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
    else {
        return Err(CoreError::Auth(format!(
            "MiniMax account {} missing real_user_id after identity resolution",
            account_id.0
        )));
    };
    meta.real_user_id = Some(real_user_id.clone());

    if meta.email.is_none()
        && let Some(ref em) = identity.email
    {
        meta.email = Some(em.clone());
    }

    let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
    let already_checked_in_today = meta.last_checkin_date.as_deref() == Some(today.as_str());

    let (summary, summary_for_persist) = if already_checked_in_today {
        let cached_streak = meta.streak_days.unwrap_or(0);
        let summary = DailyCheckinSummary {
            already_claimed: true,
            claimed_today: true,
            points_claimed: 0,
            streak_days: cached_streak,
            message: format!(
                "Today's check-in already recorded for {today}. Current streak: {cached_streak} days"
            ),
        };
        (summary, None)
    } else {
        let res = match checkin::execute_daily_checkin_with_proxy(
            upstream_client,
            &access_token,
            &real_user_id,
            region,
            proxy_url.as_deref(),
        )
        .await
        {
            Ok(s) => Ok(s),
            Err(e) if is_auth_error(&e) && !refreshed_already => {
                if let Some(fresh) = try_refresh_access_token(
                    &RefreshDeps {
                        db_pool,
                        upstream_client,
                        master_key,
                        oauth_registry: oauth_provider_registry,
                    },
                    account_id,
                    &provider_id,
                    refresh_token.as_deref(),
                    true,
                )
                .await
                {
                    access_token = fresh;
                    checkin::execute_daily_checkin_with_proxy(
                        upstream_client,
                        &access_token,
                        &real_user_id,
                        region,
                        proxy_url.as_deref(),
                    )
                    .await
                } else {
                    Err(e)
                }
            }
            Err(e) if is_transient_5xx(&e) => {
                tokio::time::sleep(Duration::from_millis(TRANSIENT_RETRY_BACKOFF_MS)).await;
                checkin::execute_daily_checkin_with_proxy(
                    upstream_client,
                    &access_token,
                    &real_user_id,
                    region,
                    proxy_url.as_deref(),
                )
                .await
            }
            Err(e) => Err(e),
        }?;
        (res.clone(), Some(res))
    };

    // AFTER checkin: refresh membership (op_group_id, tier, credit_balance)
    if let Some((op_group_id, tier, credits)) =
        crate::oauth::minimax::resolve_membership_info_with_proxy(
            upstream_client,
            &access_token,
            &real_user_id,
            region,
            proxy_url.as_deref(),
        )
        .await
    {
        meta.op_group_id = Some(op_group_id);
        if tier.is_some() {
            meta.token_plan_tier = tier;
        }
        if credits.is_some() {
            meta.credit_balance = credits;
        }
    }

    let final_email = meta.email.clone();
    let final_label = resolve_display_label(final_email.as_deref(), &identity, &real_user_id);

    let pool = Arc::clone(db_pool);
    let key = Arc::clone(master_key);
    tokio::task::spawn_blocking(move || {
        persist_minimax_checkin(
            &pool,
            &key,
            account_id,
            &meta,
            summary_for_persist.as_ref(),
            final_email.as_deref(),
            &final_label,
        )
    })
    .await
    .map_err(|e| CoreError::Internal(format!("spawn failed: {e}")))??;

    Ok(summary)
}

#[cfg(test)]
#[path = "../tests/unit/minimax_checkin.rs"]
mod tests;
