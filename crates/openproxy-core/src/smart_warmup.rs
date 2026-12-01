//! Background daemon for Smart Warmup across providers (Antigravity, Codex, Claude Code).
//!
//! Periodically scans accounts whose quota is 100% full and sends a minimal dummy
//! request to kickstart the sliding reset window early. A 4-hour cooldown prevents
//! repeated pings.

pub mod antigravity;
pub mod claude_code;
pub mod codex;
pub mod common;
pub mod traits;

#[cfg(test)]
#[path = "../tests/unit/smart_warmup__tests.rs"]
mod tests;

pub use antigravity::{AntigravityWarmupStrategy, build_warmup_request, resolve_antigravity_model};
pub use claude_code::ClaudeCodeWarmupStrategy;
pub use codex::CodexWarmupStrategy;
pub use traits::{WarmupAccountContext, WarmupStrategy, WarmupStrategyEnum};

use crate::accounts;
use crate::config::AppConfig;
use crate::ids::ProviderId;
use openproxy_adapters::upstream::UpstreamClient;
use openproxy_db::DbPool;
use openproxy_db::secrets::MasterKey;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;

/// 4-hour cooldown (since typical Pro/Team quotas reset every 3-5h).
pub const COOLDOWN_SECS: i64 = 14_400;

/// Default list of all built-in warmup strategies.
pub fn default_strategies() -> Vec<WarmupStrategyEnum> {
    vec![
        WarmupStrategyEnum::Antigravity(AntigravityWarmupStrategy::new()),
        WarmupStrategyEnum::Codex(CodexWarmupStrategy::new()),
        WarmupStrategyEnum::ClaudeCode(ClaudeCodeWarmupStrategy::new()),
    ]
}

pub fn start_smart_warmup_scheduler(
    db_pool: Arc<DbPool>,
    config: AppConfig,
    upstream: Arc<UpstreamClient>,
    master_key: Arc<MasterKey>,
) {
    let _ = start_smart_warmup_scheduler_with_cancel(db_pool, config, upstream, master_key, None);
}

pub fn start_smart_warmup_scheduler_with_cancel(
    db_pool: Arc<DbPool>,
    config: AppConfig,
    upstream: Arc<UpstreamClient>,
    master_key: Arc<MasterKey>,
    cancel_token: Option<CancellationToken>,
) -> Option<CancellationToken> {
    if !config.smart_warmup.enabled {
        tracing::debug!("Smart warmup is disabled in config; not starting scheduler");
        return None;
    }

    let interval = config.smart_warmup.interval_secs;
    if interval == 0 {
        return None;
    }

    let cancel = cancel_token.unwrap_or_default();
    let token = cancel.clone();

    tokio::spawn(async move {
        Box::pin(run_smart_warmup_scheduler(
            db_pool, config, upstream, master_key, token,
        ))
        .await;
    });

    Some(cancel)
}

pub async fn run_smart_warmup_scheduler(
    db_pool: Arc<DbPool>,
    config: AppConfig,
    upstream: Arc<UpstreamClient>,
    master_key: Arc<MasterKey>,
    cancel: CancellationToken,
) {
    if !config.smart_warmup.enabled {
        tracing::debug!("Smart warmup is disabled in config; not running scheduler");
        return;
    }

    let interval = config.smart_warmup.interval_secs;
    if interval == 0 {
        return;
    }

    tracing::info!(
        "[SmartWarmup] Scheduler started. Scanning every {}s for {} models",
        interval,
        config.smart_warmup.models.len()
    );

    crate::scheduler::run_periodic_scheduler("SmartWarmup", 0, interval, cancel, move |c| {
        let db_pool = Arc::clone(&db_pool);
        let config = config.clone();
        let upstream = Arc::clone(&upstream);
        let master_key = Arc::clone(&master_key);
        Box::pin(async move {
            run_warmup_cycle_with_cancel(&db_pool, &config, &upstream, &master_key, Some(&c)).await;
        })
    })
    .await;
}

pub async fn run_warmup_cycle_with_cancel(
    db_pool: &Arc<DbPool>,
    config: &AppConfig,
    upstream: &Arc<UpstreamClient>,
    master_key: &Arc<MasterKey>,
    cancel: Option<&CancellationToken>,
) {
    let strategies = default_strategies();
    run_warmup_cycle_with_strategies(db_pool, config, upstream, master_key, &strategies, cancel)
        .await;
}

pub async fn run_warmup_cycle_with_strategies(
    db_pool: &Arc<DbPool>,
    config: &AppConfig,
    upstream: &Arc<UpstreamClient>,
    master_key: &Arc<MasterKey>,
    strategies: &[WarmupStrategyEnum],
    cancel: Option<&CancellationToken>,
) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;

    for strategy in strategies {
        if cancel.is_some_and(|c| c.is_cancelled()) {
            break;
        }

        let provider_name = strategy.provider_id().to_string();
        let provider_id = ProviderId::new(&provider_name);

        // Read non-unhealthy candidate accounts for this provider inside spawn_blocking,
        // filtering `health_status != 'unhealthy'` in SQL before decrypting credentials.
        let (accounts_list, models_to_ping): (Vec<WarmupAccountContext>, Vec<String>) = {
            let db_pool = Arc::clone(db_pool);
            let master_key = Arc::clone(master_key);
            let p_id = provider_id.clone();
            let config_models = config.smart_warmup.models.to_vec();
            let strategy_clone = strategy.clone();
            tokio::task::spawn_blocking(move || {
                let conn = db_pool.reader();
                let candidate_ids: Vec<i64> = match conn.prepare_cached(
                    "SELECT id FROM accounts                      WHERE provider_id = ?1 AND health_status != 'unhealthy'                      ORDER BY priority ASC, id ASC",
                ) {
                    Ok(mut stmt) => match stmt.query_map(rusqlite::params![p_id.as_str()], |r| {
                        r.get::<_, i64>(0)
                    }) {
                        Ok(rows) => rows.filter_map(std::result::Result::ok).collect(),
                        Err(e) => {
                            tracing::warn!(
                                provider = %p_id,
                                error = %e,
                                "[SmartWarmup] Failed to query account ids: {e}"
                            );
                            return (Vec::new(), Vec::new());
                        }
                    },
                    Err(e) => {
                        tracing::warn!(
                            provider = %p_id,
                            error = %e,
                            "[SmartWarmup] Failed to prepare account query: {e}"
                        );
                        return (Vec::new(), Vec::new());
                    }
                };

                let extracted: Vec<WarmupAccountContext> = candidate_ids
                    .into_iter()
                    .filter_map(|id| {
                        accounts::get(&conn, crate::ids::AccountId(id), &master_key)
                            .ok()
                            .flatten()
                    })
                    .filter_map(|a| strategy_clone.extract_account(&a, &conn, &master_key))
                    .collect();

                let models = if extracted.is_empty() {
                    Vec::new()
                } else {
                    strategy_clone.resolve_models(&conn, &config_models)
                };
                (extracted, models)
            })
            .await
            .unwrap_or_default()
        };

        for acc in accounts_list {
            if cancel.is_some_and(|c| c.is_cancelled()) {
                break;
            }

            // 1. Fetch fresh quota
            let quota = match strategy.fetch_quota(upstream, &acc).await {
                Some(Ok(q)) => q,
                Some(Err(e)) => {
                    tracing::debug!(
                        provider = %provider_name,
                        account_id = acc.account_id,
                        error = %e,
                        "[SmartWarmup] Failed to fetch quota for account {}: {e}",
                        acc.account_desc
                    );
                    continue;
                }
                None => continue,
            };

            // 2. Persist fresh quota only when its payload changed from the stored snapshot
            {
                let db_pool = Arc::clone(db_pool);
                let q_persist = quota.clone();
                let acc_id = acc.account_id;
                let _ = tokio::task::spawn_blocking(move || {
                    let changed = {
                        let r = db_pool.reader();
                        quota_payload_changed(&r, acc_id, &q_persist)
                    };
                    if changed {
                        let conn = db_pool.writer();
                        let _ = crate::accounts::set_quota(
                            &conn,
                            crate::ids::AccountId(acc_id),
                            &q_persist,
                        );
                    }
                })
                .await;
            }

            for true_model_id in &models_to_ping {
                if cancel.is_some_and(|c| c.is_cancelled()) {
                    break;
                }

                // 4. Check if quota is ready for warmup
                if !strategy.is_quota_ready(&quota, true_model_id, now) {
                    tracing::debug!(
                        provider = %provider_name,
                        account_id = acc.account_id,
                        model = %true_model_id,
                        "[SmartWarmup] Skipping model '{true_model_id}' on account {}: window already ticking or quota not full",
                        acc.account_desc
                    );
                    continue;
                }

                let history_key = format!("{}:{provider_name}:{true_model_id}", acc.account_id);
                let legacy_key = format!("{}:{true_model_id}", acc.account_id);

                // 5. Check cooldown from DB history
                let last_ts = {
                    let db_pool = Arc::clone(db_pool);
                    let k1 = history_key.clone();
                    let k2 = legacy_key.clone();
                    tokio::task::spawn_blocking(move || {
                        let conn = db_pool.reader();
                        conn.query_row(
                            "SELECT last_ts FROM smart_warmup_history WHERE history_key IN (?1, ?2) ORDER BY last_ts DESC LIMIT 1",
                            rusqlite::params![k1, k2],
                            |r| r.get::<_, i64>(0),
                        )
                        .ok()
                    })
                    .await
                    .unwrap_or(None)
                };

                if let Some(ts) = last_ts
                    && now - ts < COOLDOWN_SECS
                {
                    continue; // Skip, still in cooldown
                }

                tracing::info!(
                    provider = %provider_name,
                    account_id = acc.account_id,
                    model = %true_model_id,
                    "[SmartWarmup] 🔥 Triggering dummy ping for model '{true_model_id}' on account {} (provider: '{provider_name}')",
                    acc.account_desc
                );

                // 6. Execute dummy ping
                let success = strategy.ping_model(upstream, &acc, true_model_id).await;

                if success {
                    {
                        let db_pool = Arc::clone(db_pool);
                        let k_save = history_key.clone();
                        let _ = tokio::task::spawn_blocking(move || {
                            let conn = db_pool.writer();
                            let _ = conn.execute(
                                "INSERT INTO smart_warmup_history (history_key, last_ts) VALUES (?1, ?2) \
                                 ON CONFLICT(history_key) DO UPDATE SET last_ts = excluded.last_ts",
                                rusqlite::params![k_save, now],
                            );
                        })
                        .await;
                    }

                    // Refresh and persist quota immediately so UI shows the newly ticking timer
                    if let Some(Ok(fresh_quota)) = strategy.fetch_quota(upstream, &acc).await {
                        let db_pool = Arc::clone(db_pool);
                        let acc_id = acc.account_id;
                        let _ = tokio::task::spawn_blocking(move || {
                            let conn = db_pool.writer();
                            let _ = crate::accounts::set_quota(
                                &conn,
                                crate::ids::AccountId(acc_id),
                                &fresh_quota,
                            );
                        })
                        .await;
                    }
                }

                // Pause between models
                if let Some(token) = cancel {
                    tokio::select! {
                        () = token.cancelled() => break,
                        () = sleep(Duration::from_secs(6)) => {}
                    }
                } else {
                    sleep(Duration::from_secs(6)).await;
                }
            }

            // Pause between accounts
            if let Some(token) = cancel {
                tokio::select! {
                    () = token.cancelled() => break,
                    () = sleep(Duration::from_secs(15)) => {}
                }
            } else {
                sleep(Duration::from_secs(15)).await;
            }
        }
    }

    if cancel.is_some_and(|c| c.is_cancelled()) {
        return;
    }

    // Prune entries older than 24h
    let cutoff = now - 86_400;
    {
        let db_pool = Arc::clone(db_pool);
        let _ = tokio::task::spawn_blocking(move || {
            let conn = db_pool.writer();
            let _ = conn.execute(
                "DELETE FROM smart_warmup_history WHERE last_ts <= ?1",
                rusqlite::params![cutoff],
            );
        })
        .await;
    }
}

/// Backwards compatibility helper for tests.
pub fn is_model_quota_ready_for_warmup(
    quota: &openproxy_types::AccountQuota,
    true_model_id: &str,
    now: i64,
) -> bool {
    AntigravityWarmupStrategy::new().is_quota_ready(quota, true_model_id, now)
}

fn quota_payload_changed(
    conn: &rusqlite::Connection,
    account_id: i64,
    next: &openproxy_types::AccountQuota,
) -> bool {
    use rusqlite::OptionalExtension;

    type StoredQuotaTuple = (
        Option<i64>,
        Option<i64>,
        Option<String>,
        Option<i64>,
        Option<i64>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
        Option<String>,
    );

    let Ok(mut stmt) = conn.prepare_cached(
        "SELECT quota_session_used, quota_session_limit, quota_session_reset_at,                 quota_weekly_used, quota_weekly_limit, quota_weekly_reset_at,                 quota_plan_name, quota_fetch_error, quota_model_details, quota_pools          FROM accounts WHERE id = ?1",
    ) else {
        return true;
    };

    let Ok(Some(cur)) = stmt
        .query_row(
            rusqlite::params![account_id],
            |r| -> rusqlite::Result<StoredQuotaTuple> {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                ))
            },
        )
        .optional()
    else {
        return true;
    };

    let prior = openproxy_types::AccountQuota {
        pools: cur.9.as_deref().and_then(|s| serde_json::from_str(s).ok()),
        ..openproxy_types::AccountQuota::empty()
    };
    let merged = next.clone().merge_over_previous(Some(&prior));
    let next_details: Option<String> = merged
        .model_details
        .as_ref()
        .and_then(|d| serde_json::to_string(d).ok())
        .filter(|s| s != "null" && s != "[]");
    let next_pools: Option<String> = merged
        .pools
        .as_deref()
        .filter(|p| !p.is_empty())
        .and_then(|p| serde_json::to_string(p).ok());

    cur != (
        merged.session_used,
        merged.session_limit,
        merged.session_reset_at,
        merged.weekly_used,
        merged.weekly_limit,
        merged.weekly_reset_at,
        merged.plan_name,
        merged.fetch_error,
        next_details,
        next_pools,
    )
}
