//! Background daemon and runner for MiniMax daily check-in (signin rewards).

mod persistence;

use std::collections::HashMap;
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

pub use self::persistence::resolve_display_label;
use self::persistence::{
    LoadedAccountState, PersistCheckinInput, default_region_for_provider, load_account_state,
    persist_minimax_checkin, user_id_from_jwt,
};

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
const INTER_ACCOUNT_DELAY_MS: u64 = 2_000;
const TRANSIENT_RETRY_BACKOFF_MS: u64 = 2_000;
const FAILURE_COOLDOWN_SECS: u64 = 900; // 15 minutes
const MAX_FAILURE_COOLDOWN_ENTRIES: usize = 512;

/// Returns `true` when `id` is a MiniMax provider or alias.
pub fn is_minimax_provider(id: &str) -> bool {
    MINIMAX_PROVIDERS.contains(&id)
}

static INFLIGHT_LOCKS: OnceLock<std::sync::Mutex<HashMap<i64, Weak<tokio::sync::Mutex<()>>>>> =
    OnceLock::new();

fn account_inflight_lock(account_id: AccountId) -> Arc<tokio::sync::Mutex<()>> {
    let map_mutex = INFLIGHT_LOCKS.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    let mut guard = map_mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.retain(|_, weak| weak.strong_count() > 0);
    if let Some(existing) = guard.get(&account_id.0).and_then(Weak::upgrade) {
        return existing;
    }
    let lock = Arc::new(tokio::sync::Mutex::new(()));
    guard.insert(account_id.0, Arc::downgrade(&lock));
    lock
}

static FAILURE_COOLDOWNS: OnceLock<std::sync::Mutex<HashMap<i64, Instant>>> = OnceLock::new();

fn failure_cooldown_remaining_at(account_id: AccountId, now: Instant) -> Option<Duration> {
    let map_mutex = FAILURE_COOLDOWNS.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    let mut guard = map_mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.retain(|_, until| *until > now);
    guard
        .get(&account_id.0)
        .and_then(|until| until.checked_duration_since(now))
}

fn record_failure_cooldown_at(account_id: AccountId, now: Instant, ttl: Duration) {
    let map_mutex = FAILURE_COOLDOWNS.get_or_init(|| std::sync::Mutex::new(HashMap::new()));
    let mut guard = map_mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.retain(|_, until| *until > now);
    if guard.len() >= MAX_FAILURE_COOLDOWN_ENTRIES
        && !guard.contains_key(&account_id.0)
        && let Some(oldest_key) = guard
            .iter()
            .min_by_key(|(_, until)| **until)
            .map(|(k, _)| *k)
    {
        guard.remove(&oldest_key);
    }
    guard.insert(account_id.0, now + ttl);
}

fn clear_failure_cooldown(account_id: AccountId) {
    if let Some(map_mutex) = FAILURE_COOLDOWNS.get() {
        let mut guard = map_mutex
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.remove(&account_id.0);
    }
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

        match run_account_checkin_with_proxy(
            db_pool,
            upstream_client,
            master_key,
            oauth_provider_registry,
            account_id,
            None,
            cancel,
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

pub(crate) fn is_transient_5xx(err: &CoreError) -> bool {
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

async fn sleep_cancelable(duration: Duration, cancel: Option<&CancellationToken>) -> bool {
    if let Some(c) = cancel {
        tokio::select! {
            biased;
            () = c.cancelled() => false,
            () = tokio::time::sleep(duration) => true,
        }
    } else {
        tokio::time::sleep(duration).await;
        true
    }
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
        None,
    )
    .await
}

/// Executes daily checkin on a single account with an optional pre-resolved proxy URL
/// and optional cooperative cancellation token.
pub async fn run_account_checkin_with_proxy(
    db_pool: &Arc<DbPool>,
    upstream_client: &Arc<UpstreamClient>,
    master_key: &Arc<MasterKey>,
    oauth_provider_registry: &Arc<OAuthProviderRegistry>,
    account_id: AccountId,
    proxy_override: Option<&str>,
    cancel: Option<&CancellationToken>,
) -> Result<DailyCheckinSummary> {
    let inflight = account_inflight_lock(account_id);
    let _guard = inflight.lock().await;

    let today = chrono::Utc::now().format("%Y-%m-%d").to_string();

    if let Some(remaining) = failure_cooldown_remaining_at(account_id, Instant::now()) {
        tracing::debug!(
            account_id = account_id.0,
            cooldown_remaining_secs = remaining.as_secs(),
            "[MiniMaxCheckin] Skipping check-in while account is in transient failure cooldown"
        );
        return Ok(DailyCheckinSummary {
            already_claimed: false,
            claimed_today: false,
            points_claimed: 0,
            streak_days: 0,
            message: format!(
                "Check-in skipped: transient failure cooldown active ({}s remaining)",
                remaining.as_secs()
            ),
        });
    }

    let LoadedAccountState {
        provider_id,
        label,
        access_token: loaded_access_token,
        refresh_token,
        expires_at,
        mut meta,
    } = load_account_state(db_pool, master_key, account_id).await?;

    let already_checked_in_today = meta.last_checkin_date.as_deref() == Some(today.as_str());
    let needs_enrichment = meta.credit_balance.is_none()
        || meta
            .real_user_id
            .as_deref()
            .is_none_or(|s| s.trim().is_empty())
        || label.as_deref().unwrap_or("").trim().is_empty();

    if already_checked_in_today && !needs_enrichment {
        let cached_streak = meta.streak_days.unwrap_or(0);
        return Ok(DailyCheckinSummary {
            already_claimed: true,
            claimed_today: true,
            points_claimed: 0,
            streak_days: cached_streak,
            message: format!(
                "Today's check-in already recorded for {today}. Current streak: {cached_streak} days"
            ),
        });
    }

    let refresh_deps = RefreshDeps {
        db_pool,
        upstream_client,
        master_key,
        oauth_registry: oauth_provider_registry,
    };

    let mut refreshed_already = false;
    let mut access_token = match loaded_access_token {
        Some(tok) if !tok.trim().is_empty() => tok,
        _ => {
            if let Some(fresh) = try_refresh_access_token(
                &refresh_deps,
                account_id,
                &provider_id,
                refresh_token.as_deref(),
                true,
            )
            .await
            {
                refreshed_already = true;
                fresh
            } else {
                return Err(CoreError::Auth(format!(
                    "MiniMax account {} missing access_token and OAuth refresh unavailable",
                    account_id.0
                )));
            }
        }
    };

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

    if !refreshed_already
        && crate::oauth::pipeline_token_needs_refresh(
            expires_at.as_deref(),
            Some(access_token.as_str()),
            &provider_id,
        )
        && let Some(fresh) = try_refresh_access_token(
            &refresh_deps,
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

    let has_real_user_id = meta
        .real_user_id
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty());
    let has_email = meta.email.as_deref().is_some_and(|s| !s.trim().is_empty());

    let mut identity = if has_real_user_id && has_email {
        MiniMaxIdentity {
            real_user_id: meta.real_user_id.clone(),
            email: meta.email.clone(),
            display_name: None,
        }
    } else {
        crate::oauth::minimax::resolve_user_identity_with_proxy(
            upstream_client,
            &access_token,
            region,
            proxy_url.as_deref(),
        )
        .await
    };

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
            &refresh_deps,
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
                    &refresh_deps,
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
                if sleep_cancelable(Duration::from_millis(TRANSIENT_RETRY_BACKOFF_MS), cancel).await
                {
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
            Err(e) => Err(e),
        };

        let res = match res {
            Ok(s) => {
                clear_failure_cooldown(account_id);
                s
            }
            Err(e) => {
                if is_transient_5xx(&e) {
                    record_failure_cooldown_at(
                        account_id,
                        Instant::now(),
                        Duration::from_secs(FAILURE_COOLDOWN_SECS),
                    );
                }
                return Err(e);
            }
        };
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
    let checkin_date = today;

    let pool = Arc::clone(db_pool);
    let key = Arc::clone(master_key);
    tokio::task::spawn_blocking(move || {
        persist_minimax_checkin(
            &pool,
            &key,
            account_id,
            &PersistCheckinInput {
                meta: &meta,
                summary: summary_for_persist.as_ref(),
                checkin_date: &checkin_date,
                final_email: final_email.as_deref(),
                final_label: &final_label,
            },
        )
    })
    .await
    .map_err(|e| CoreError::Internal(format!("spawn failed: {e}")))??;

    Ok(summary)
}

#[cfg(test)]
#[path = "../tests/unit/minimax_checkin.rs"]
mod tests;
