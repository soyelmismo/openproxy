//! Background synchronization and adaptive validation services for free proxies.

use super::{BackgroundService, db_exists};
use openproxy_adapters::upstream::CancellationToken;
use std::sync::Arc;
use std::time::Duration;

/// Periodically synchronizes and health-tests free public proxy lists.
pub struct FreeProxiesSyncService {
    pub db_pool: Arc<openproxy_db::DbPool>,
    pub validation_lock: Arc<tokio::sync::Mutex<()>>,
}

impl BackgroundService for FreeProxiesSyncService {
    fn name(&self) -> &'static str {
        "free_proxies_sync"
    }

    async fn run(&self, cancel: CancellationToken) {
        let interval_hours: u64 = std::env::var("OPENPROXY_PROXIES_SYNC_INTERVAL_HOURS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(6)
            .max(1);

        tokio::select! {
            biased;
            () = cancel.cancelled() => return,
            () = tokio::time::sleep(Duration::from_secs(20)) => {}
        }

        if db_exists(
            &self.db_pool,
            "SELECT EXISTS(SELECT 1 FROM free_proxies WHERE updated_at >= datetime('now', '-6 hours'))",
        )
        .await
        {
            tokio::select! {
                () = cancel.cancelled() => return,
                () = tokio::time::sleep(Duration::from_secs(interval_hours * 3600)) => {}
            }
        }

        let mut backoff_secs: u64 = 0;
        loop {
            // A full validation pass probes thousands of public proxies and
            // can take minutes: never let it hold service shutdown hostage.
            let next_sleep = tokio::select! {
                () = cancel.cancelled() => break,
                next = sync_proxies_iteration(
                    &self.db_pool,
                    &self.validation_lock,
                    interval_hours,
                    &mut backoff_secs,
                ) => next,
            };

            tokio::select! {
                () = cancel.cancelled() => break,
                () = tokio::time::sleep(Duration::from_secs(next_sleep)) => {}
            }
        }
    }
}

const fn next_proxy_sync_backoff_secs(prev: u64) -> u64 {
    match prev {
        0 => 300,
        300 => 600,
        600 => 1800,
        _ => 3600,
    }
}

async fn sync_proxies_iteration(
    db_pool: &Arc<openproxy_db::DbPool>,
    validation_lock: &Arc<tokio::sync::Mutex<()>>,
    interval_hours: u64,
    backoff_secs: &mut u64,
) -> u64 {
    if !db_exists(
        db_pool,
        "SELECT EXISTS(SELECT 1 FROM proxy_sources WHERE active = 1)",
    )
    .await
    {
        *backoff_secs = 0;
        return interval_hours * 3600;
    }
    tracing::info!("running scheduled background proxy sync");
    let next = match openproxy_core::free_proxies::sync_all_providers(Arc::clone(db_pool)).await {
        Ok(summary) => {
            tracing::info!(added = summary.added, "background proxy sync completed");
            if summary.fetched == 0 {
                *backoff_secs = next_proxy_sync_backoff_secs(*backoff_secs);
                tracing::warn!(
                    retry_secs = *backoff_secs,
                    "0 proxies fetched, backing off before retry"
                );
                *backoff_secs
            } else {
                *backoff_secs = 0;
                if let Ok(_guard) = validation_lock.try_lock() {
                    openproxy_core::free_proxies::test_all_proxies(Arc::clone(db_pool)).await;
                }
                interval_hours * 3600
            }
        }
        Err(e) => {
            *backoff_secs = next_proxy_sync_backoff_secs(*backoff_secs);
            tracing::error!(
                retry_secs = *backoff_secs,
                "background proxy sync failed: {e}"
            );
            *backoff_secs
        }
    };
    unsafe {
        libmimalloc_sys::mi_collect(true);
    }
    next
}

/// Periodically validates and health-checks existing and candidate free proxies.
///
/// Uses an adaptive cadence: while `unknown` proxies remain in the backlog,
/// sleeps `interval_secs.min(90)` between bounded batches so the queue drains
/// quickly without sustained memory spikes; once drained (`unknown == 0`),
/// sleeps the full `interval_secs` (default 1800s / 30 min).
pub struct FreeProxiesValidatorService {
    pub db_pool: Arc<openproxy_db::DbPool>,
    pub validation_lock: Arc<tokio::sync::Mutex<()>>,
}

impl BackgroundService for FreeProxiesValidatorService {
    fn name(&self) -> &'static str {
        "free_proxies_validator"
    }

    async fn run(&self, cancel: CancellationToken) {
        let interval_secs: u64 = std::env::var("OPENPROXY_PROXIES_VALIDATION_INTERVAL_SECS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(1800)
            .max(30);

        // Stagger after FreeProxiesSyncService's 20s startup tick so both do
        // not launch concurrent `test_all_proxies` passes at boot.
        tokio::select! {
            biased;
            () = cancel.cancelled() => return,
            () = tokio::time::sleep(Duration::from_secs(60)) => {}
        }

        loop {
            let mut ran_pass = false;
            if db_exists(
                &self.db_pool,
                "SELECT EXISTS(SELECT 1 FROM free_proxies)                  AND (EXISTS(SELECT 1 FROM proxy_sources WHERE active = 1)                       OR EXISTS(SELECT 1 FROM providers WHERE use_proxies = 1))",
            )
            .await
                && let Ok(_guard) = self.validation_lock.try_lock()
            {
                tokio::select! {
                    () = cancel.cancelled() => break,
                    () = openproxy_core::free_proxies::test_all_proxies(Arc::clone(&self.db_pool)) => {}
                }
                unsafe {
                    libmimalloc_sys::mi_collect(true);
                }
                ran_pass = true;
            }

            let next_sleep = if ran_pass
                && db_exists(
                    &self.db_pool,
                    "SELECT EXISTS(SELECT 1 FROM free_proxies WHERE status = 'unknown')",
                )
                .await
            {
                interval_secs.min(90)
            } else {
                interval_secs
            };

            tokio::select! {
                () = cancel.cancelled() => break,
                () = tokio::time::sleep(Duration::from_secs(next_sleep)) => {}
            }
        }
    }
}
