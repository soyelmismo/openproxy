//! Background quota synchronization: periodically refreshes quota for every account
//! of a provider that supports it, and hosts the single-account refresh shared with
//! the manual UI endpoint.

use crate::AppConfig;
use crate::ids::AccountId;
use crate::oauth::OAuthProviderRegistry;
use crate::quota::AccountQuota;
use openproxy_adapters::adapters::ProviderAdapterEnum;
use openproxy_adapters::upstream::UpstreamClient;
use openproxy_db::DbPool;
use openproxy_db::secrets::MasterKey;
use parking_lot::RwLock;
use std::sync::Arc;
use tokio::time::{Duration, sleep};
use tokio_util::sync::CancellationToken;

const QUOTA_LOW_ABSOLUTE_FLOOR: i64 = 1_000;

pub fn start_quota_sync_scheduler(
    db_pool: Arc<DbPool>,
    config: AppConfig,
    upstream_client: Arc<UpstreamClient>,
    master_key: Arc<MasterKey>,
    adapters: Arc<RwLock<Arc<Vec<ProviderAdapterEnum>>>>,
    oauth_provider_registry: Arc<OAuthProviderRegistry>,
) -> Option<CancellationToken> {
    start_quota_sync_scheduler_with_cancel(
        db_pool,
        config,
        upstream_client,
        master_key,
        adapters,
        oauth_provider_registry,
        None,
    )
}

pub fn start_quota_sync_scheduler_with_cancel(
    db_pool: Arc<DbPool>,
    config: AppConfig,
    upstream_client: Arc<UpstreamClient>,
    master_key: Arc<MasterKey>,
    adapters: Arc<RwLock<Arc<Vec<ProviderAdapterEnum>>>>,
    oauth_provider_registry: Arc<OAuthProviderRegistry>,
    cancel_token: Option<CancellationToken>,
) -> Option<CancellationToken> {
    if !config.quota_sync.enabled {
        tracing::debug!("Quota sync daemon is disabled in config; not starting scheduler");
        return None;
    }

    let interval = config.quota_sync.interval_secs;
    if interval == 0 {
        return None;
    }

    let cancel = cancel_token.unwrap_or_default();
    let token = cancel.clone();

    tokio::spawn(async move {
        Box::pin(run_quota_sync_scheduler(
            db_pool,
            config,
            upstream_client,
            master_key,
            adapters,
            oauth_provider_registry,
            token,
        ))
        .await;
    });

    Some(cancel)
}

pub async fn run_quota_sync_scheduler(
    db_pool: Arc<DbPool>,
    config: AppConfig,
    upstream_client: Arc<UpstreamClient>,
    master_key: Arc<MasterKey>,
    adapters: Arc<RwLock<Arc<Vec<ProviderAdapterEnum>>>>,
    oauth_provider_registry: Arc<OAuthProviderRegistry>,
    cancel: CancellationToken,
) {
    if !config.quota_sync.enabled {
        tracing::debug!("Quota sync daemon is disabled in config; not starting scheduler");
        return;
    }

    let interval = config.quota_sync.interval_secs;
    if interval == 0 {
        return;
    }

    tracing::info!(
        "[QuotaSync] Scheduler started. Scanning every {}s",
        interval
    );

    // initial delay: do not hit DB/network during the boot stampede
    crate::scheduler::run_periodic_scheduler("QuotaSync", 30, interval, cancel, move |c| {
        let db_pool = Arc::clone(&db_pool);
        let config = config.clone();
        let upstream_client = Arc::clone(&upstream_client);
        let master_key = Arc::clone(&master_key);
        let adapters = Arc::clone(&adapters);
        let oauth_provider_registry = Arc::clone(&oauth_provider_registry);
        async move {
            Box::pin(run_quota_sync_cycle(
                &db_pool,
                &config,
                &upstream_client,
                &master_key,
                &adapters,
                &oauth_provider_registry,
                Some(&c),
            ))
            .await;
        }
    })
    .await;
}

fn get_supported_providers(adapters: &Arc<RwLock<Arc<Vec<ProviderAdapterEnum>>>>) -> Vec<String> {
    let ads = adapters.read();
    ads.iter()
        .filter(|a| a.metadata().quota_refresh_supported)
        .map(|a| a.id().to_string())
        .collect()
}

async fn fetch_accounts_to_sync(
    db_pool: &Arc<DbPool>,
    supported_providers: Vec<String>,
) -> Vec<AccountId> {
    let db_pool = Arc::clone(db_pool);
    tokio::task::spawn_blocking(move || {
        let conn = db_pool.reader();
        let mut target_accounts = Vec::new();
        let Ok(mut stmt) = conn.prepare_cached(
            "SELECT id FROM accounts              WHERE provider_id = ?1                AND (health_status != 'unhealthy'                     OR provider_id IN ('claude-code', 'claude', 'antigravity'))",
        ) else {
            return target_accounts;
        };
        for provider_str in &supported_providers {
            if let Ok(rows) = stmt.query_map(rusqlite::params![provider_str.as_str()], |r| {
                r.get::<_, i64>(0)
            }) {
                for id in rows.flatten() {
                    target_accounts.push(AccountId(id));
                }
            }
        }
        target_accounts
    })
    .await
    .unwrap_or_default()
}

async fn wait_quota_sync_delay(delay_ms: u64, cancel_token: Option<&CancellationToken>) -> bool {
    if delay_ms == 0 {
        return false;
    }
    if let Some(token) = cancel_token {
        tokio::select! {
            () = token.cancelled() => true,
            () = sleep(Duration::from_millis(delay_ms)) => false,
        }
    } else {
        sleep(Duration::from_millis(delay_ms)).await;
        false
    }
}

async fn run_quota_sync_cycle(
    db_pool: &Arc<DbPool>,
    config: &AppConfig,
    upstream_client: &Arc<UpstreamClient>,
    master_key: &Arc<MasterKey>,
    adapters: &Arc<RwLock<Arc<Vec<ProviderAdapterEnum>>>>,
    oauth_registry: &Arc<OAuthProviderRegistry>,
    cancel_token: Option<&CancellationToken>,
) {
    tracing::debug!("[QuotaSync] Starting cycle");

    let supported_providers = get_supported_providers(adapters);
    if supported_providers.is_empty() {
        return;
    }

    let accounts_to_sync = fetch_accounts_to_sync(db_pool, supported_providers.clone()).await;

    let delay_ms = config.quota_sync.delay_between_accounts_ms;
    let supported_refs: Vec<&str> = supported_providers
        .iter()
        .map(std::string::String::as_str)
        .collect();

    for account_id in accounts_to_sync {
        if cancel_token.is_some_and(|t| t.is_cancelled()) {
            break;
        }

        if let Err(e) = Box::pin(refresh_single_account_quota(
            account_id,
            db_pool,
            master_key,
            &supported_refs,
            upstream_client,
            oauth_registry,
        ))
        .await
        {
            tracing::warn!(
                "[QuotaSync] Failed to refresh quota for account {}: {e}",
                account_id.0
            );
        }

        if wait_quota_sync_delay(delay_ms, cancel_token).await {
            break;
        }
    }

    tracing::debug!("[QuotaSync] Cycle completed");
}

pub(crate) mod checkin;
pub(crate) mod refresh;

pub use refresh::refresh_single_account_quota;

#[cfg(test)]
pub(crate) use checkin::persist_autoclaw_checkin;
#[cfg(test)]
pub(crate) use refresh::{clear_live_limited_after_refresh, quota_pool_health};

#[cfg(test)]
#[path = "../tests/unit/quota_sync_pool_tests.rs"]
mod pool_tests;

pub fn compute_low_quota_signal(q: &AccountQuota) -> Option<(&'static str, i64, i64)> {
    if let (Some(used), Some(limit)) = (q.session_used, q.session_limit) {
        let remaining = limit.saturating_sub(used).max(0);
        if is_low(remaining, limit) {
            return Some(("session", remaining, limit));
        }
    } else if let Some(used) = q.session_used {
        let _ = used;
    }

    if let (Some(used), Some(limit)) = (q.weekly_used, q.weekly_limit) {
        let remaining = limit.saturating_sub(used).max(0);
        if is_low(remaining, limit) {
            return Some(("weekly", remaining, limit));
        }
    }
    None
}

pub fn is_low(remaining: i64, limit: i64) -> bool {
    if limit > 0 {
        i128::from(remaining) * 10 < i128::from(limit)
    } else {
        remaining < QUOTA_LOW_ABSOLUTE_FLOOR
    }
}

#[cfg(test)]
#[path = "../tests/unit/quota_sync__tests.rs"]
mod tests;
