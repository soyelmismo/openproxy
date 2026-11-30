use std::collections::HashMap;
use std::num::NonZero;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

use governor::{Quota, RateLimiter};
use openproxy_adapters::upstream::UpstreamClient;
use openproxy_db::secrets::MasterKey;
use openproxy_types::accounts::HealthStatus;

use crate::oauth::{
    DbRef, OAuthProvider, OAuthProviderRegistry, OAuthRefreshParams, TokenRefreshCoordinator,
    TokenResponse,
};

/// Maximum refresh lead time across all providers (900s = 15 min).
/// Used as the SQL query window; per-provider filtering happens in Rust.
const MAX_REFRESH_LEAD_SECS: i64 = 900;

/// Anti-burst stagger delay between consecutive account refreshes.
const STAGGER_DELAY_SECS: u64 = 3;

/// Settle gap after each refresh to protect Auth0 from rapid-fire calls.
const SETTLE_GAP_SECS: u64 = 2;

/// Upper bound on in-flight refresh tasks materialized simultaneously in `JoinSet`.
const MAX_CONCURRENT_REFRESHES: usize = 16;

/// Consecutive failures before marking an account `unhealthy`.
pub(crate) const UNHEALTHY_THRESHOLD: u32 = 3;

/// Maximum backoff delay for retrying failed refreshes (1 hour).
pub(crate) const MAX_BACKOFF_SECS: u64 = 3600;

/// Base backoff interval in seconds (doubles each failure).
pub(crate) const BASE_BACKOFF_SECS: u64 = 60;

pub async fn start_refresh_scheduler(
    db_pool: std::sync::Arc<openproxy_db::DbPool>,
    master_key: std::sync::Arc<MasterKey>,
    upstream_client: Arc<UpstreamClient>,
    registry: Arc<OAuthProviderRegistry>,
    check_interval_secs: u64,
) {
    let cancel = CancellationToken::new();
    run_refresh_scheduler(
        db_pool,
        master_key,
        upstream_client,
        registry,
        check_interval_secs,
        cancel,
    )
    .await;
}

/// Run the OAuth token refresh scheduler with cancellation support.
///
/// Selects cancel ONLY on idle ticks; batches are awaited to completion so no
/// JoinSet tasks or database writes in flight are dropped. Checks cancellation between batches.
pub async fn run_refresh_scheduler(
    db_pool: std::sync::Arc<openproxy_db::DbPool>,
    master_key: std::sync::Arc<MasterKey>,
    upstream_client: Arc<UpstreamClient>,
    registry: Arc<OAuthProviderRegistry>,
    check_interval_secs: u64,
    cancel: CancellationToken,
) {
    if cancel.is_cancelled() {
        tracing::debug!("oauth refresh scheduler: cancelled before start");
        return;
    }

    backfill_missing_expiries(&db_pool, &master_key, &registry).await;

    let mut tick =
        tokio::time::interval(std::time::Duration::from_secs(check_interval_secs.max(1)));
    // Skip the first immediate tick while respecting cancellation.
    tokio::select! {
        () = cancel.cancelled() => {
            tracing::debug!("oauth refresh scheduler: cancelled during initial tick");
            return;
        }
        _ = tick.tick() => {}
    }

    let mut tracking = RefreshTrackingState::default();

    loop {
        tokio::select! {
            () = cancel.cancelled() => {
                tracing::info!("oauth refresh scheduler: cancelled during idle tick");
                break;
            }
            _ = tick.tick() => {}
        }

        if cancel.is_cancelled() {
            break;
        }

        tick_refresh_cycle(
            &db_pool,
            &master_key,
            &upstream_client,
            &registry,
            &mut tracking,
            &cancel,
        )
        .await;

        if cancel.is_cancelled() {
            break;
        }
    }
}

/// Fills missing `expires_at` values from the access token's own `exp` claim.
///
/// Accounts that already lost their deadline stay hidden from the expiring set
/// until something rewrites it, and the pipeline reads a null deadline as fresh,
/// so they would sit unused until a request came back 401. Their own token
/// already carries the instant, so recover it at startup instead of waiting for
/// a failure to surface.
///
/// Runs once per process start; the scheduler's undated-account pass covers
/// anything that appears later in the same run.
async fn backfill_missing_expiries(
    db_pool: &Arc<openproxy_db::DbPool>,
    master_key: &Arc<MasterKey>,
    registry: &Arc<OAuthProviderRegistry>,
) {
    let db_pool = Arc::clone(db_pool);
    let master_key = Arc::clone(master_key);
    let registry = Arc::clone(registry);
    let recovered = tokio::task::spawn_blocking(move || {
        let read_conn = db_pool.reader();
        let accounts =
            match crate::accounts::list_undated_oauth_accounts(&read_conn, master_key.as_ref()) {
                Ok(accounts) => accounts,
                Err(e) => {
                    tracing::warn!(
                        error = %e,
                        "oauth refresh scheduler: failed to list accounts missing a deadline"
                    );
                    return 0;
                }
            };

        let mut recovered = 0;
        for account in accounts {
            if let Some(provider) = registry.get(account.provider_id.as_str())
                && !provider.access_tokens_expire()
            {
                continue;
            }
            let access_token =
                crate::accounts::decrypt_access_token(&read_conn, account.id, master_key.as_ref())
                    .ok();
            let Some(expires_at) = access_token
                .as_deref()
                .and_then(openproxy_adapters::jwt::exp_rfc3339)
            else {
                continue;
            };
            let write_conn = db_pool.writer();
            match crate::accounts::set_oauth_expires_at(&write_conn, account.id.0, &expires_at) {
                Ok(()) => recovered += 1,
                Err(e) => tracing::warn!(
                    account = account.id.0,
                    error = %e,
                    "oauth refresh scheduler: failed to restore a missing deadline"
                ),
            }
        }
        recovered
    })
    .await
    .unwrap_or(0);

    if recovered > 0 {
        tracing::info!(
            count = recovered,
            "oauth refresh scheduler: restored missing token deadlines from JWT exp claims"
        );
    }
}

const TRACKING_PRUNE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(600);

#[derive(Default)]
struct RefreshTrackingState {
    failure_counts: HashMap<i64, u32>,
    last_refresh_attempts: HashMap<i64, chrono::DateTime<chrono::Utc>>,
    last_prune_at: Option<std::time::Instant>,
}

async fn tick_refresh_cycle(
    db_pool: &Arc<openproxy_db::DbPool>,
    master_key: &Arc<MasterKey>,
    upstream_client: &Arc<UpstreamClient>,
    registry: &Arc<OAuthProviderRegistry>,
    tracking: &mut RefreshTrackingState,
    cancel: &CancellationToken,
) {
    let failure_counts = &mut tracking.failure_counts;
    let last_refresh_attempts = &mut tracking.last_refresh_attempts;
    let accounts = fetch_expiring_oauth_accounts(db_pool, master_key).await;
    let accounts = filter_accounts_due(accounts);
    if accounts.is_empty() {
        if !failure_counts.is_empty() || !last_refresh_attempts.is_empty() {
            let should_prune = tracking
                .last_prune_at
                .is_none_or(|t| t.elapsed() >= TRACKING_PRUNE_INTERVAL);
            if should_prune {
                prune_stale_tracking_entries(db_pool, failure_counts, last_refresh_attempts).await;
                tracking.last_prune_at = Some(std::time::Instant::now());
            }
        } else {
            shrink_tracking_maps_if_needed(failure_counts, last_refresh_attempts);
        }
        return;
    }

    tracing::debug!(
        count = accounts.len(),
        "oauth refresh: accounts due for refresh"
    );

    let account_ids: Vec<_> = accounts.iter().map(|a| a.id).collect();
    let mut refresh_tokens = {
        let db_pool = Arc::clone(db_pool);
        let master_key = Arc::clone(master_key);
        let ids = account_ids;
        tokio::task::spawn_blocking(move || {
            let conn = db_pool.reader();
            crate::accounts::decrypt_refresh_tokens(&conn, &ids, &master_key)
        })
        .await
        .unwrap_or_else(|_| Ok(std::collections::HashMap::new()))
        .unwrap_or_else(|e| {
            tracing::warn!(error = %e, "oauth refresh scheduler: failed to batch decrypt refresh tokens");
            std::collections::HashMap::new()
        })
    };

    let quota = match Quota::with_period(std::time::Duration::from_secs(STAGGER_DELAY_SECS)) {
        Some(q) => q.allow_burst(NonZero::<u32>::MIN),
        None => Quota::per_second(NonZero::<u32>::MIN),
    };
    let limiter = RateLimiter::direct(quota);
    let mut join_set = tokio::task::JoinSet::new();

    for account in accounts {
        let Some(provider) = registry.get(account.provider_id.as_str()) else {
            tracing::debug!(
                provider = %account.provider_id,
                "oauth refresh: no provider impl found, skipping"
            );
            continue;
        };

        if !provider.supports_refresh() {
            tracing::debug!(
                provider = %account.provider_id,
                account = account.id.0,
                "oauth refresh: provider does not support token refresh, skipping"
            );
            continue;
        }

        let account_id = account.id.0;
        if let Some(last_attempt) = last_refresh_attempts.get(&account_id) {
            let failure_count = failure_counts.get(&account_id).copied().unwrap_or(0);
            let backoff = backoff_seconds(failure_count);
            let elapsed = chrono::Utc::now().signed_duration_since(*last_attempt);
            if elapsed.num_seconds() < backoff as i64 {
                continue;
            }
        }

        let refresh_token = match refresh_tokens.remove(&account.id) {
            Some(Ok(Some(t))) => t,
            Some(Ok(None)) => {
                tracing::debug!(
                    account = account_id,
                    "oauth refresh: no refresh token stored, skipping"
                );
                continue;
            }
            Some(Err(e)) => {
                tracing::warn!(
                    account = account_id,
                    error = %e,
                    "oauth refresh: failed to decrypt refresh token"
                );
                continue;
            }
            None => {
                tracing::warn!(
                    account = account_id,
                    "oauth refresh: refresh token not found in batch"
                );
                continue;
            }
        };

        // Bound in-flight tasks before materializing another refresh future.
        while join_set.len() >= MAX_CONCURRENT_REFRESHES {
            if let Some(res) = join_set.join_next().await {
                handle_join_result(res, db_pool, failure_counts, last_refresh_attempts).await;
            }
        }

        // Pace spawns before allocating the task future so thousands of
        // accounts never sit queued in RAM awaiting the rate limiter.
        tokio::select! {
            biased;
            () = cancel.cancelled() => {
                break;
            }
            () = limiter.until_ready() => {}
        }

        last_refresh_attempts.insert(account_id, chrono::Utc::now());

        let upstream_client = Arc::clone(upstream_client);
        let db_pool = Arc::clone(db_pool);
        let master_key = Arc::clone(master_key);
        let task_cancel = cancel.child_token();

        join_set.spawn(async move {
            let res = TokenRefreshCoordinator::global()
                .refresh_and_store(OAuthRefreshParams {
                    provider_id: account.provider_id.as_str(),
                    provider,
                    refresh_token: &refresh_token,
                    upstream_client: &upstream_client,
                    account_id: account.id,
                    db: DbRef::Pool(&db_pool),
                    master_key: &master_key,
                    force: false,
                })
                .await;

            tokio::select! {
                biased;
                () = task_cancel.cancelled() => {}
                () = tokio::time::sleep(std::time::Duration::from_secs(SETTLE_GAP_SECS)) => {}
            }
            (account, res)
        });
    }

    while let Some(res) = join_set.join_next().await {
        handle_join_result(res, db_pool, failure_counts, last_refresh_attempts).await;
    }

    prune_stale_tracking_entries(db_pool, failure_counts, last_refresh_attempts).await;
}

async fn handle_join_result(
    res: std::result::Result<
        (
            crate::accounts::Account,
            openproxy_types::error::Result<TokenResponse>,
        ),
        tokio::task::JoinError,
    >,
    db_pool: &Arc<openproxy_db::DbPool>,
    failure_counts: &mut HashMap<i64, u32>,
    last_refresh_attempts: &mut HashMap<i64, chrono::DateTime<chrono::Utc>>,
) {
    let (account, result) = match res {
        Ok(r) => r,
        Err(e) => {
            tracing::error!(error = %e, "oauth refresh task panicked");
            return;
        }
    };

    match result {
        Ok(token) => {
            handle_refresh_success(
                db_pool,
                &account,
                &token,
                failure_counts,
                last_refresh_attempts,
            )
            .await;
        }
        Err(e) => {
            handle_refresh_failure(db_pool, &account, &e, failure_counts).await;
        }
    }
}

async fn fetch_expiring_oauth_accounts(
    db_pool: &Arc<openproxy_db::DbPool>,
    master_key: &Arc<MasterKey>,
) -> Vec<crate::accounts::Account> {
    let db_pool = Arc::clone(db_pool);
    let master_key = Arc::clone(master_key);
    tokio::task::spawn_blocking(move || {
        let conn = db_pool.reader();
        let mut accounts = crate::accounts::list_expiring_oauth_accounts(
            &conn,
            MAX_REFRESH_LEAD_SECS,
            master_key.as_ref(),
        )
        .unwrap_or_else(|e| {
            tracing::warn!(error = %e, "oauth refresh scheduler: failed to list expiring accounts");
            Vec::new()
        });
        // Rows left without a deadline by older builds (or by a token response
        // that carried neither `expires_in` nor an `exp` claim) are not in the
        // expiring set, yet they are exactly the ones that never get renewed.
        // Their deadline is unknown, not absent, so they must be checked.
        match crate::accounts::list_undated_oauth_accounts(&conn, master_key.as_ref()) {
            Ok(undated) => accounts.extend(undated),
            Err(e) => tracing::warn!(
                error = %e,
                "oauth refresh scheduler: failed to list accounts without a deadline"
            ),
        }
        accounts
    })
    .await
    .unwrap_or_default()
}

fn filter_accounts_due(accounts: Vec<crate::accounts::Account>) -> Vec<crate::accounts::Account> {
    accounts
        .into_iter()
        .filter(|a| match a.expires_at.as_deref() {
            // No deadline recorded: due by definition, otherwise the row
            // stays invisible to every refresh path forever.
            None => true,
            Some(ts) => {
                super::resolve::pipeline_token_needs_refresh(Some(ts), None, &a.provider_id.0)
            }
        })
        .collect()
}

async fn handle_refresh_success(
    db_pool: &Arc<openproxy_db::DbPool>,
    account: &crate::accounts::Account,
    token: &TokenResponse,
    failure_counts: &mut HashMap<i64, u32>,
    last_refresh_attempts: &mut HashMap<i64, chrono::DateTime<chrono::Utc>>,
) {
    let account_id = account.id.0;
    failure_counts.remove(&account_id);
    last_refresh_attempts.remove(&account_id);

    let db_pool = Arc::clone(db_pool);
    let acc_id = account.id;
    let _ = tokio::task::spawn_blocking(move || {
        let conn = db_pool.writer();
        if let Err(e) = crate::accounts::set_health(&conn, acc_id, HealthStatus::Healthy) {
            tracing::warn!(
                account = account_id,
                error = %e,
                "oauth refresh: failed to set health to healthy"
            );
        }
    })
    .await;

    tracing::info!(
        account = account_id,
        provider = %account.provider_id,
        token_type = %token.token_type,
        "oauth refresh: tokens refreshed successfully"
    );
}

async fn handle_refresh_failure(
    db_pool: &Arc<openproxy_db::DbPool>,
    account: &crate::accounts::Account,
    err: &openproxy_types::error::CoreError,
    failure_counts: &mut HashMap<i64, u32>,
) {
    let account_id = account.id.0;
    let count = failure_counts.entry(account_id).or_insert(0);
    *count += 1;

    let new_health = if *count >= UNHEALTHY_THRESHOLD {
        HealthStatus::Unhealthy
    } else {
        HealthStatus::Degraded
    };

    let db_pool = Arc::clone(db_pool);
    let acc_id = account.id;
    let count_val = *count;
    let provider_id_str = account.provider_id.as_str().to_string();
    let err_str = err.to_string();
    let is_unrecoverable = err_str.contains("invalid_grant")
        || err_str.contains("Invalid refresh token")
        || err_str.contains("invalid_client")
        || err_str.contains("unauthorized_client");

    let _ = tokio::task::spawn_blocking(move || {
        let conn = db_pool.writer();
        // Keep the row due whether or not the failure looks terminal. Erasing
        // the deadline used to hide the account from every refresh path, so one
        // failure meant the credentials were never exercised again and the
        // refresh token lapsed server-side. The failure backoff below, not a
        // missing deadline, is what paces retries.
        if let Err(due_err) = crate::accounts::mark_oauth_expiry_due(&conn, acc_id.0) {
            tracing::warn!(
                account = account_id,
                error = %due_err,
                "oauth refresh: failed to keep account due for retry"
            );
        }
        if is_unrecoverable {
            tracing::warn!(
                account = account_id,
                provider = %provider_id_str,
                "oauth refresh: provider rejected the grant; credentials kept and retried with backoff"
            );
        }
        if let Err(update_err) = crate::accounts::set_health(&conn, acc_id, new_health) {
            tracing::warn!(
                account = account_id,
                error = %update_err,
                "oauth refresh: failed to update health status"
            );
        }

        if count_val >= UNHEALTHY_THRESHOLD {
            let dedup_key = format!("{}:{}", crate::notifications::CODE_OAUTH_EXPIRED, account_id);
            let payload = serde_json::json!({
                "code": crate::notifications::CODE_OAUTH_EXPIRED,
                "message": format!(
                    "OAuth token for account {} on {} expired or could not be refreshed ({} consecutive failures)",
                    account_id, provider_id_str, count_val,
                ),
                "provider_id": &provider_id_str,
                "details": {
                    "account_id": account_id,
                    "provider_id": &provider_id_str,
                    "reason": "refresh_failed",
                    "consecutive_failures": count_val,
                },
            });
            let _ = crate::notifications::insert_and_broadcast(
                &conn,
                crate::notifications::KIND_SYSTEM,
                &payload,
                Some(&dedup_key),
                Some(&provider_id_str),
            );
        }
    })
    .await;

    tracing::warn!(
        account = account_id,
        provider = %account.provider_id,
        error = %err,
        consecutive_failures = *count,
        health = new_health.as_str(),
        "oauth refresh: token refresh failed"
    );
}

async fn prune_stale_tracking_entries(
    db_pool: &Arc<openproxy_db::DbPool>,
    failure_counts: &mut HashMap<i64, u32>,
    last_refresh_attempts: &mut HashMap<i64, chrono::DateTime<chrono::Utc>>,
) {
    let db_pool = Arc::clone(db_pool);
    let live_account_ids: Option<std::collections::HashSet<i64>> =
        tokio::task::spawn_blocking(move || {
            let conn = db_pool.reader();
            match crate::accounts::list_oauth_account_ids(&conn) {
                Ok(ids) => Some(ids.into_iter().collect()),
                Err(e) => {
                    tracing::debug!(
                        error = %e,
                        "oauth refresh: failed to list live account ids for prune"
                    );
                    None
                }
            }
        })
        .await
        .unwrap_or(None);

    if let Some(live_account_ids) = live_account_ids {
        let before_fc = failure_counts.len();
        let before_lra = last_refresh_attempts.len();
        failure_counts.retain(|id, _| live_account_ids.contains(id));
        last_refresh_attempts.retain(|id, _| live_account_ids.contains(id));
        let pruned_fc = before_fc - failure_counts.len();
        let pruned_lra = before_lra - last_refresh_attempts.len();
        if pruned_fc > 0 || pruned_lra > 0 {
            tracing::debug!(
                pruned_failure_counts = pruned_fc,
                pruned_last_refresh_attempts = pruned_lra,
                "oauth refresh: pruned stale account tracking entries"
            );
        }
    }
    shrink_tracking_maps_if_needed(failure_counts, last_refresh_attempts);
}

fn shrink_tracking_maps_if_needed(
    failure_counts: &mut HashMap<i64, u32>,
    last_refresh_attempts: &mut HashMap<i64, chrono::DateTime<chrono::Utc>>,
) {
    if failure_counts.capacity() > failure_counts.len().saturating_mul(4)
        && failure_counts.capacity() > 32
    {
        failure_counts.shrink_to_fit();
    }
    if last_refresh_attempts.capacity() > last_refresh_attempts.len().saturating_mul(4)
        && last_refresh_attempts.capacity() > 32
    {
        last_refresh_attempts.shrink_to_fit();
    }
}

/// Compute exponential backoff in seconds for a given failure count.
/// Returns `BASE_BACKOFF_SECS * 2^(count-1)`, capped at `MAX_BACKOFF_SECS`.
pub(crate) fn backoff_seconds(failure_count: u32) -> u64 {
    if failure_count == 0 {
        return BASE_BACKOFF_SECS;
    }
    let shift = (failure_count - 1).min(31); // Prevent overflow on u64::wrapping_shl
    let raw = BASE_BACKOFF_SECS.wrapping_shl(shift);
    std::cmp::min(raw, MAX_BACKOFF_SECS)
}
