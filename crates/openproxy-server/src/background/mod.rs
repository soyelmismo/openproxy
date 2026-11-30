//! Background daemon supervision and unified lifecycle traits.

use openproxy_adapters::upstream::CancellationToken;
use parking_lot::RwLock;
use std::sync::Arc;
use std::time::Duration;

mod claude_profile;
pub mod client_contract;
mod codebuddy_contract;
#[cfg(feature = "payments")]
pub mod credits_watcher;
pub mod runner;
pub mod supervisor;
// Factories del refresco de contratos de cliente (wiring en state/background.rs).
pub(crate) use claude_profile::claude_refresh_service;
pub(crate) use codebuddy_contract::codebuddy_refresh_service;
pub use runner::{DriverContractJob, RefreshableDriver, run_capture_round, run_refresh_round};
pub use supervisor::BackgroundSupervisor;

/// Unified trait for background daemons and services with graceful shutdown support.
pub trait BackgroundService: Send + Sync + 'static {
    /// Human-readable identifier for tracing and metrics.
    fn name(&self) -> &'static str;

    /// Runs the service until `cancel` is signaled.
    fn run(&self, cancel: CancellationToken) -> impl std::future::Future<Output = ()> + Send;
}

/// Run an async callback on a fixed interval until `cancel` fires or the callback returns `false`.
pub(crate) async fn run_periodic<F, Fut>(
    interval: Duration,
    skip_first_tick: bool,
    missed_tick_behavior: Option<tokio::time::MissedTickBehavior>,
    cancel: CancellationToken,
    mut tick_fn: F,
) where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let mut tick = tokio::time::interval(interval);
    if let Some(behavior) = missed_tick_behavior {
        tick.set_missed_tick_behavior(behavior);
    }
    if skip_first_tick {
        tick.tick().await;
    }
    loop {
        tokio::select! {
            () = cancel.cancelled() => break,
            _ = tick.tick() => {
                if !tick_fn().await {
                    break;
                }
            }
        }
    }
}

/// Run a periodic DB write task via [`openproxy_db::DbPool::spawn_write`] with
/// `MissedTickBehavior::Delay` until `cancel` fires, logging errors uniformly.
#[cfg(feature = "payments")]
pub(crate) async fn run_periodic_db_write<T, W, H>(
    db_pool: &Arc<openproxy_db::DbPool>,
    interval: Duration,
    cancel: CancellationToken,
    error_msg: &'static str,
    work: W,
    on_ok: H,
) where
    T: Send + 'static,
    W: Fn(&mut rusqlite::Connection) -> openproxy_types::Result<T> + Copy + Send + 'static,
    H: Fn(T),
{
    run_periodic(
        interval,
        false,
        Some(tokio::time::MissedTickBehavior::Delay),
        cancel,
        || async {
            let pool = Arc::clone(db_pool);
            match pool.spawn_write(work).await {
                Ok(value) => on_ok(value),
                Err(e) => tracing::warn!(error = %e, "{error_msg}"),
            }
            true
        },
    )
    .await;
}

/// Periodically prunes expired combo target cooldowns.
pub struct CooldownPrunerService {
    pub db_pool: Arc<openproxy_db::DbPool>,
    pub interval: Duration,
}

impl BackgroundService for CooldownPrunerService {
    fn name(&self) -> &'static str {
        "cooldown_pruner"
    }

    async fn run(&self, cancel: CancellationToken) {
        run_periodic(self.interval, true, None, cancel, || async {
            let pool = Arc::clone(&self.db_pool);
            if let Err(e) = tokio::task::spawn_blocking(move || {
                let w = pool.writer();
                let _ = openproxy_pipeline::repository::prune_expired_cooldowns(&w);
            })
            .await
            {
                tracing::warn!(service = "cooldown_pruner", "prune task join failed: {e}");
            }
            true
        })
        .await;
    }
}

/// Periodically prunes expired request/response bodies and headers based on TTL.
pub struct RecordingTtlPrunerService {
    pub db_pool: Arc<openproxy_db::DbPool>,
    pub recording_ttl_secs_cell: Arc<RwLock<i64>>,
    pub interval: Duration,
}

impl BackgroundService for RecordingTtlPrunerService {
    fn name(&self) -> &'static str {
        "recording_ttl_pruner"
    }

    async fn run(&self, cancel: CancellationToken) {
        run_periodic(self.interval, true, None, cancel, || async {
            let ttl = *self.recording_ttl_secs_cell.read();
            let pool = Arc::clone(&self.db_pool);
            if let Err(e) = tokio::task::spawn_blocking(move || {
                let _ = openproxy_core::usage::prune_expired_recording_bodies(&pool.writer(), ttl);
            })
            .await
            {
                tracing::warn!(
                    service = "recording_ttl_pruner",
                    "prune task join failed: {e}"
                );
            }
            true
        })
        .await;
    }
}

/// Periodically runs rate limiter bucket cleanup.
pub struct RateLimiterCleanupService {
    pub rate_limiter: Arc<dyn openproxy_core::rate_limit::RateLimiter>,
    pub interval: Duration,
}

impl BackgroundService for RateLimiterCleanupService {
    fn name(&self) -> &'static str {
        "rate_limiter_cleanup"
    }

    async fn run(&self, cancel: CancellationToken) {
        run_periodic(self.interval, true, None, cancel, || async {
            self.rate_limiter.cleanup();
            true
        })
        .await;
    }
}

/// Periodically performs memory allocator trimming, SQLite shrinking and cache eviction.
pub struct MemoryCleanupService {
    pub db_pool: Arc<openproxy_db::DbPool>,
    pub selection_registry: Arc<openproxy_types::SelectionRegistry>,
    pub circuit_breaker: openproxy_pipeline::circuit_breaker::CircuitBreakerRegistry,
    pub predictive_limiter: Arc<openproxy_pipeline::PredictiveRateLimiter>,
    pub api_key_cache:
        Arc<dashmap::DashMap<String, (Arc<openproxy_core::api_keys::ApiKey>, std::time::Instant)>>,
    pub session_affinity: Arc<openproxy_pipeline::SessionAffinityRegistry>,
    pub message_threads: Arc<openproxy_pipeline::MessageThreadRegistry>,
    pub read_flights: Arc<crate::state::ReadFlights>,
    pub public_auth_limiter: Arc<crate::middleware::auth_throttle::AuthFailureLimiter>,
    pub admin_limiter: Arc<crate::handlers::admin::auth::AdminAuthLimiter>,
    pub ws_tickets: Arc<crate::state::WsTicketStore>,
    pub oauth_states: Arc<crate::handlers::admin::oauth::OAuthStateStore>,
    #[cfg(feature = "payments")]
    pub checkout_admission: Arc<crate::handlers::credits_gateway::CheckoutAdmission>,
}

impl MemoryCleanupService {
    /// Perform an allocator trim, SQLite pool memory shrink, and abandoned request sweep.
    pub async fn run_cleanup_pass(&self) {
        self.run_cleanup_pass_with(true).await;
    }

    /// Perform allocator trimming with explicit collect intensity and SQLite pool shrinking.
    pub async fn run_cleanup_pass_with(&self, force_collect: bool) {
        // Periodic sweep + shrink for abandoned inflight requests (>5m TTL).
        openproxy_core::usage::prune_and_shrink_inflight();

        // SQLite pool shrink on a blocking thread; mimalloc collects here.
        let pool = Arc::clone(&self.db_pool);
        let _ = tokio::task::spawn_blocking(move || {
            pool.shrink_memory();
            unsafe {
                libmimalloc_sys::mi_collect(true);
            }
        })
        .await;

        // Fan-out across Tokio worker threads with a bounded barrier so each
        // worker's thread-local mimalloc heap collects and purges freed pages.
        let worker_count = tokio::runtime::Handle::current()
            .metrics()
            .num_workers()
            .clamp(1, 16);
        let barrier = Arc::new(tokio::sync::Barrier::new(worker_count));
        let mut handles = Vec::with_capacity(worker_count);
        for _ in 0..worker_count {
            let b = Arc::clone(&barrier);
            handles.push(tokio::spawn(async move {
                let _ = tokio::time::timeout(Duration::from_millis(50), b.wait()).await;
                unsafe {
                    libmimalloc_sys::mi_collect(force_collect);
                }
            }));
        }
        for handle in handles {
            let _ = handle.await;
        }
    }
}

impl BackgroundService for MemoryCleanupService {
    fn name(&self) -> &'static str {
        "memory_cleanup"
    }

    async fn run(&self, cancel: CancellationToken) {
        // Early trims at T+5s and T+8s purge startup/discovery allocations before T+10s.
        let early_5s = tokio::time::sleep(Duration::from_secs(5));
        let early_8s = tokio::time::sleep(Duration::from_secs(8));
        tokio::pin!(early_5s);
        tokio::pin!(early_8s);

        let mut ran_5s = false;
        let mut ran_8s = false;

        let mut fast_tick = tokio::time::interval_at(
            tokio::time::Instant::now() + Duration::from_secs(12),
            Duration::from_secs(30),
        );
        let mut slow_counter: u32 = 0;

        loop {
            tokio::select! {
                biased;
                () = cancel.cancelled() => break,
                () = &mut early_5s, if !ran_5s => {
                    ran_5s = true;
                    self.run_cleanup_pass_with(true).await;
                }
                () = &mut early_8s, if !ran_8s => {
                    ran_8s = true;
                    self.run_cleanup_pass_with(true).await;
                }
                _ = fast_tick.tick() => {
                    self.run_cleanup_pass_with(true).await;

                    slow_counter = slow_counter.wrapping_add(1);
                    if slow_counter.is_multiple_of(4) {
                        let now = std::time::Instant::now();
                        self.api_key_cache.retain(|_, (_, exp)| now < *exp);
                        if self.api_key_cache.len().saturating_mul(4)
                            < self.api_key_cache.capacity()
                        {
                            self.api_key_cache.shrink_to_fit();
                        }
                        openproxy_adapters::adapters::antigravity::prune_plan_cache();
                        openproxy_core::usage::prune_and_shrink_inflight();
                        openproxy_core::oauth::TokenRefreshCoordinator::global().prune_idle();
                        let _ = self.selection_registry.prune_stale(Duration::from_hours(1));
                        let _ = self.circuit_breaker.prune_idle(Duration::from_hours(1));
                        let _ = self.predictive_limiter.prune_stale(Duration::from_hours(1));
                        let _ = self.session_affinity.prune();
                        let _ = self.message_threads.prune_expired();
                        self.read_flights.prune_and_shrink();
                        self.public_auth_limiter.prune_and_shrink();
                        self.admin_limiter.prune_and_shrink();
                        self.ws_tickets.prune_and_shrink();
                        self.oauth_states.prune_and_shrink();
                        #[cfg(feature = "payments")]
                        self.checkout_admission.prune_and_shrink();
                        let pool_clone = Arc::clone(&self.db_pool);
                        let _ = tokio::task::spawn_blocking(move || {
                            pool_clone.shrink_memory();
                            pool_clone.checkpoint_wal();
                            unsafe {
                                libmimalloc_sys::mi_collect(true);
                            }
                        })
                        .await;
                    }
                }
            }
        }
    }
}

/// Periodically prunes historical usage rows and performs incremental/full SQLite auto-vacuum.
pub struct MaintenanceVacuumService {
    pub db_pool: Arc<openproxy_db::DbPool>,
    pub maintenance_cell: Arc<RwLock<openproxy_types::config::MaintenanceConfig>>,
    pub vacuum_status: Arc<RwLock<crate::state::VacuumStatus>>,
}

impl BackgroundService for MaintenanceVacuumService {
    fn name(&self) -> &'static str {
        "maintenance_vacuum"
    }

    async fn run(&self, cancel: CancellationToken) {
        let mut prune_tick = tokio::time::interval(Duration::from_hours(1));
        // Initialize vacuum_counter to fire on the very first hour tick after startup
        let mut vacuum_counter: u32 = u32::MAX;
        loop {
            tokio::select! {
                () = cancel.cancelled() => break,
                _ = prune_tick.tick() => {
                    let (auto_vacuum, interval_hours, retention_days) = {
                        let m = self.maintenance_cell.read();
                        (
                            m.auto_vacuum,
                            (m.interval_secs / 3600) as u32,
                            m.usage_retention_days,
                        )
                    };
                    let pool = Arc::clone(&self.db_pool);
                    if let Err(e) = tokio::task::spawn_blocking(move || {
                        prune_usage_and_dead_proxies(&pool, retention_days);
                    })
                    .await
                    {
                        tracing::warn!(service = "maintenance_vacuum", "prune task join failed: {e}");
                    }
                    let interval_ticks = interval_hours.max(1);
                    vacuum_counter = vacuum_counter.wrapping_add(1);
                    if auto_vacuum && vacuum_counter >= interval_ticks {
                        vacuum_counter = 0;
                        let pool = Arc::clone(&self.db_pool);
                        let vac_status = Arc::clone(&self.vacuum_status);
                        if let Err(e) = tokio::task::spawn_blocking(move || {
                            execute_vacuum_cycle(&pool, &vac_status, interval_hours, auto_vacuum);
                        })
                        .await
                        {
                            tracing::warn!(service = "maintenance_vacuum", "vacuum task join failed: {e}");
                        }
                    }
                }
            }
        }
    }
}

/// Runs the boot-time backfill (provider seed, model-metadata backfill,
/// `recompute_costs`, `cost::backfill_usage_pricing`, bootstrap key creation) on a
/// background task so the listener socket binds immediately. The first tick fires
/// right after `spawn`, then it sleeps `interval` between passes so pricing drift
/// is picked up over time.
///
/// Status flows through [`crate::state::BackfillStatus`] so the admin UI can show
/// a "warming up" / "backfilling" banner during the `backfill_usage_pricing`
/// full-table scan.
pub struct BackfillService {
    pub db_pool: Arc<openproxy_db::DbPool>,
    pub backfill_status: Arc<parking_lot::RwLock<crate::state::BackfillStatus>>,
    pub interval: Duration,
}

impl BackgroundService for BackfillService {
    fn name(&self) -> &'static str {
        "backfill"
    }

    async fn run(&self, cancel: CancellationToken) {
        // Initial delay isolates T+1s..T+10s startup RSS window before backfill.
        let default_delay = if cfg!(test) {
            Duration::from_millis(20)
        } else {
            Duration::from_secs(18)
        };
        let initial_delay = std::env::var("OPENPROXY_BACKFILL_INITIAL_DELAY_SECS")
            .ok()
            .and_then(|s| s.parse().ok())
            .map_or(default_delay, Duration::from_secs);

        tokio::select! {
            biased;
            () = cancel.cancelled() => return,
            () = tokio::time::sleep(initial_delay) => {}
        }

        if self.run_one_pass().await.is_none() {
            return;
        }

        // Skip the immediate tick: one pass already ran above.
        run_periodic(self.interval, true, None, cancel, || async {
            self.run_one_pass().await.is_some()
        })
        .await;
    }
}

impl BackfillService {
    /// Execute a single backfill pass on a blocking worker thread.
    /// Returns `None` if the service was cancelled mid-pass.
    async fn run_one_pass(&self) -> Option<()> {
        {
            let mut st = self.backfill_status.write();
            st.in_progress = true;
        }
        let pool = Arc::clone(&self.db_pool);
        let join = tokio::task::spawn_blocking(move || {
            let res = {
                let w = pool.writer();
                crate::state::run_boot_backfill(&w)
            };
            pool.shrink_memory();
            unsafe {
                libmimalloc_sys::mi_collect(true);
            }
            res
        })
        .await;

        unsafe {
            libmimalloc_sys::mi_collect(true);
        }

        let result_str;
        let mut touched = 0usize;
        match join {
            Ok(Ok(n)) => {
                touched = n;
                result_str = "ok".to_string();
                tracing::info!(touched, "boot backfill pass complete");
            }
            Ok(Err(e)) => {
                result_str = e.to_string();
                tracing::warn!(error = %e, "boot backfill pass failed");
            }
            Err(e) if e.is_cancelled() => return None,
            Err(e) => {
                result_str = e.to_string();
                tracing::warn!(error = %e, "boot backfill task join failed");
            }
        }

        let now = chrono::Utc::now().to_rfc3339();
        {
            let mut st = self.backfill_status.write();
            st.in_progress = false;
            st.last_run = Some(now);
            st.last_result = Some(result_str);
            st.last_repriced = Some(touched);
        }
        Some(())
    }
}

async fn db_exists(db_pool: &Arc<openproxy_db::DbPool>, sql: &'static str) -> bool {
    let pool = Arc::clone(db_pool);
    tokio::task::spawn_blocking(move || {
        pool.try_reader_for(Duration::from_secs(2))
            .is_some_and(|r| {
                r.query_row(sql, [], |row| row.get::<_, i64>(0))
                    .unwrap_or(0)
                    != 0
            })
    })
    .await
    .unwrap_or(false)
}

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

        loop {
            // A full validation pass probes thousands of public proxies and
            // can take minutes: never let it hold service shutdown hostage.
            let next_sleep = tokio::select! {
                () = cancel.cancelled() => break,
                next = sync_proxies_iteration(&self.db_pool, &self.validation_lock, interval_hours) => next,
            };

            tokio::select! {
                () = cancel.cancelled() => break,
                () = tokio::time::sleep(Duration::from_secs(next_sleep)) => {}
            }
        }
    }
}

async fn sync_proxies_iteration(
    db_pool: &Arc<openproxy_db::DbPool>,
    validation_lock: &Arc<tokio::sync::Mutex<()>>,
    interval_hours: u64,
) -> u64 {
    if !db_exists(
        db_pool,
        "SELECT EXISTS(SELECT 1 FROM proxy_sources WHERE active = 1)",
    )
    .await
    {
        return interval_hours * 3600;
    }
    tracing::info!("running scheduled background proxy sync");
    let next = match openproxy_core::free_proxies::sync_all_providers(Arc::clone(db_pool)).await {
        Ok(summary) => {
            tracing::info!(added = summary.added, "background proxy sync completed");
            if summary.fetched == 0 {
                tracing::warn!("0 proxies fetched, retrying in 5 minutes");
                300
            } else {
                if let Ok(_guard) = validation_lock.try_lock() {
                    openproxy_core::free_proxies::test_all_proxies(Arc::clone(db_pool)).await;
                }
                interval_hours * 3600
            }
        }
        Err(e) => {
            tracing::error!("background proxy sync failed: {e}");
            300
        }
    };
    unsafe {
        libmimalloc_sys::mi_collect(true);
    }
    next
}

/// Periodically validates and health-checks existing and candidate free proxies.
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
            .unwrap_or(120)
            .max(30);

        // Stagger after FreeProxiesSyncService's 20s startup tick so both do
        // not launch concurrent `test_all_proxies` passes at boot.
        tokio::select! {
            biased;
            () = cancel.cancelled() => return,
            () = tokio::time::sleep(Duration::from_secs(60)) => {}
        }

        loop {
            if db_exists(&self.db_pool, "SELECT EXISTS(SELECT 1 FROM free_proxies)").await
                && let Ok(_guard) = self.validation_lock.try_lock()
            {
                tokio::select! {
                    () = cancel.cancelled() => break,
                    () = openproxy_core::free_proxies::test_all_proxies(Arc::clone(&self.db_pool)) => {}
                }
                unsafe {
                    libmimalloc_sys::mi_collect(true);
                }
            }

            tokio::select! {
                () = cancel.cancelled() => break,
                () = tokio::time::sleep(Duration::from_secs(interval_secs)) => {}
            }
        }
    }
}

/// Runs OAuth refresh scheduler with cancellation support.
pub struct OAuthRefreshService {
    pub db_pool: Arc<openproxy_db::DbPool>,
    pub master_key: Arc<openproxy_db::secrets::MasterKey>,
    pub upstream_client: Arc<openproxy_adapters::upstream::UpstreamClient>,
    pub oauth_provider_registry: Arc<openproxy_core::oauth::OAuthProviderRegistry>,
}

impl BackgroundService for OAuthRefreshService {
    fn name(&self) -> &'static str {
        "oauth_refresh"
    }

    async fn run(&self, cancel: CancellationToken) {
        scheduler_services::with_core_cancellation(cancel, |core_cancel| {
            openproxy_core::oauth::run_refresh_scheduler(
                Arc::clone(&self.db_pool),
                Arc::clone(&self.master_key),
                Arc::clone(&self.upstream_client),
                Arc::clone(&self.oauth_provider_registry),
                60,
                core_cancel,
            )
        })
        .await;
    }
}

/// Runs models.dev pricing & model catalog sync scheduler.
pub struct ModelsDevSyncService {
    pub db_pool: Arc<openproxy_db::DbPool>,
    pub upstream_client: Arc<openproxy_adapters::upstream::UpstreamClient>,
    pub interval_secs: u64,
}

impl BackgroundService for ModelsDevSyncService {
    fn name(&self) -> &'static str {
        "models_dev_sync"
    }

    async fn run(&self, cancel: CancellationToken) {
        openproxy_core::models_dev_sync::run_sync_scheduler(
            Arc::clone(&self.db_pool),
            Arc::clone(&self.upstream_client),
            self.interval_secs,
            cancel,
        )
        .await;
    }
}

pub(crate) fn prune_usage_and_dead_proxies(
    prune_pool: &Arc<openproxy_db::DbPool>,
    retention_days: u32,
) {
    if retention_days > 0 {
        if let Some(w) = prune_pool.try_writer_for(std::time::Duration::from_secs(5)) {
            match openproxy_core::usage::prune_expired_usage_rows(&w, i64::from(retention_days)) {
                Ok(deleted) if deleted > 0 => {
                    tracing::info!(deleted, retention_days, "pruned expired usage records");
                }
                Ok(_) => {}
                Err(e) => {
                    tracing::warn!(error = %e, "usage prune failed");
                }
            }
        } else {
            tracing::warn!("prune_usage_and_dead_proxies: writer lock contention, skipping tick");
            return;
        }
    }
    if let Some(w) = prune_pool.try_writer_for(std::time::Duration::from_secs(5)) {
        let _ = openproxy_core::free_proxies::prune_dead_proxies(&w);
    } else {
        tracing::warn!(
            "prune_usage_and_dead_proxies: writer lock contention, skipping dead-proxy prune"
        );
    }
    // W1 retention: notifications older than 1 day are deleted only when
    // they are archived or read — unread active rows are never touched.
    // Runs on the same hourly maintenance tick as usage pruning.
    if let Some(w) = prune_pool.try_writer_for(std::time::Duration::from_secs(5)) {
        match openproxy_db::notifications::prune(&w) {
            Ok(deleted) if deleted > 0 => {
                tracing::info!(deleted, "pruned stale notifications (retention 1 day)");
            }
            Ok(_) => {}
            Err(e) => {
                tracing::warn!(error = %e, "notification prune failed");
            }
        }
    } else {
        tracing::warn!(
            "prune_usage_and_dead_proxies: writer lock contention, skipping notification prune"
        );
    }
}

pub(crate) fn execute_vacuum_cycle(
    prune_pool: &Arc<openproxy_db::DbPool>,
    vac_status: &RwLock<crate::state::VacuumStatus>,
    interval_hours: u32,
    auto_vacuum: bool,
) {
    {
        let mut st = vac_status.write();
        st.in_progress = true;
    }
    // Reopen DB connections to refresh page cache before vacuum cycle
    let _ = prune_pool.reopen();

    let vacuum_result = match prune_pool.try_writer_for(std::time::Duration::from_secs(30)) {
        Some(w) => {
            let _ = w.pragma_update(None, "auto_vacuum", "INCREMENTAL");
            // Check how many free pages SQLite currently has
            let free_pages: i64 = w
                .query_row("PRAGMA freelist_count;", [], |r| r.get(0))
                .unwrap_or(0);

            if free_pages > 0 {
                // Perform incremental vacuum for up to free_pages (or chunks of 5000)
                let pages_to_vacuum = free_pages.min(5000);
                match w.pragma_update(None, "incremental_vacuum", pages_to_vacuum) {
                    Ok(()) => {
                        let _ = w.pragma_update(None, "wal_checkpoint", "TRUNCATE");
                        Ok(())
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "incremental_vacuum failed, falling back to full VACUUM");
                        w.execute_batch("VACUUM;")
                    }
                }
            } else {
                Ok(())
            }
        }
        None => {
            tracing::warn!("execute_vacuum_cycle: writer lock contention, skipping cycle");
            Err(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
                Some("writer lock contention".into()),
            ))
        }
    };
    let now = chrono::Utc::now().to_rfc3339();
    let result_str = match vacuum_result {
        Ok(()) => {
            let _ = prune_pool.reopen();
            "ok".to_string()
        }
        Err(e) => e.to_string(),
    };
    {
        let mut st = vac_status.write();
        st.in_progress = false;
        st.last_run = Some(now);
        st.last_result = Some(result_str);
        if auto_vacuum {
            let next = chrono::Utc::now() + chrono::Duration::hours(i64::from(interval_hours));
            st.next_scheduled = Some(next.to_rfc3339());
        } else {
            st.next_scheduled = None;
        }
    }
}

pub mod scheduler_services;
pub use scheduler_services::*;

#[cfg(test)]
#[path = "../../tests/unit/background__tests.rs"]
mod tests;
