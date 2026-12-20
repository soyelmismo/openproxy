//! Application state shared across all handlers.
//!
//! `AppState` is built once at startup and cloned (via inner `Arc`s) into every
//! axum handler. It owns the parsed [`AppConfig`], the SQLite [`DbPool`], the
//! [`MasterKey`] used to decrypt provider API keys at request time, the built-in
//! [`ProviderAdapter`] registry, and a shared [`UpstreamClient`] for upstream
//! LLM calls.
//!
//! Heavy fields are `Arc`-wrapped so handler signatures stay cheap to clone and
//! the type is `Send + Sync` by construction.

mod background;
mod builder;
mod init;
mod last_used;
#[cfg(test)]
#[path = "../../tests/unit/state__last_used_tests.rs"]
mod last_used_tests;
mod read_flights;
#[cfg(test)]
#[path = "../../tests/unit/state__tests.rs"]
mod tests;
mod ws_tickets;

pub(crate) use init::{run_boot_backfill, run_periodic_usage_backfill};
pub use read_flights::ReadFlights;
pub use ws_tickets::WsTicketStore;

use openproxy_adapters::adapters;
use openproxy_adapters::upstream::UpstreamClient;
use openproxy_core::{AppConfig, discovery_scheduler::DiscoveryScheduler, oauth};
use openproxy_db as db;
use openproxy_db::MasterKey;
use parking_lot::RwLock;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// Per-process application state, wrapped in a single `Arc` so `AppState::clone()`
/// is one atomic increment with zero allocations.
#[derive(Clone)]
pub struct AppState(Arc<AppStateInner>);

impl std::ops::Deref for AppState {
    type Target = AppStateInner;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

pub struct AppStateInner {
    config: AppConfig,
    db_pool: Arc<db::DbPool>,
    master_key: Arc<MasterKey>,
    services: Arc<crate::services::Services>,
    read_flights: Arc<read_flights::ReadFlights>,
    last_used: Arc<last_used::LastUsedBatcher>,
    #[cfg(feature = "payments")]
    checkout_batcher: crate::handlers::checkout_batch::CheckoutBatcher,
    #[cfg(feature = "payments")]
    delivery_batcher: crate::handlers::delivery_batch::DeliveryBatcher,
    adapters: Arc<RwLock<Arc<Vec<adapters::ProviderAdapterEnum>>>>,
    rate_limiter: Arc<dyn openproxy_core::rate_limit::RateLimiter>,
    inflight_limiter: Arc<openproxy_core::rate_limit::InFlightLimiter>,
    inflight_byte_budget: Arc<openproxy_core::rate_limit::InFlightByteBudget>,
    /// Per-IP admission control for the checkout surface (payments only):
    /// strict budget on order creation, poll budget on status/reveal/ack.
    /// Root fix for the jitter-space exhaustion DoS.
    #[cfg(feature = "payments")]
    checkout_admission: Arc<crate::handlers::credits_gateway::CheckoutAdmission>,
    upstream_client: Arc<UpstreamClient>,
    usage_tx: tokio::sync::broadcast::Sender<openproxy_types::usage::RecentUsageRow>,
    stage_tx: tokio::sync::broadcast::Sender<openproxy_types::usage::StageEvent>,
    models_refreshed_tx:
        tokio::sync::broadcast::Sender<openproxy_types::models::ModelsRefreshedEvent>,
    record_bodies_and_headers: Arc<AtomicBool>,
    recording_dirty: Arc<AtomicBool>,
    timeouts_cell: Arc<RwLock<openproxy_types::config::TimeoutsConfig>>,
    compression_mode_cell: Arc<RwLock<openproxy_compression::CompressionMode>>,
    recording_ttl_secs_cell: Arc<RwLock<i64>>,
    discovery_scheduler: Arc<DiscoveryScheduler>,
    oauth_provider_registry: Arc<openproxy_core::oauth::OAuthProviderRegistry>,
    idle_chunk_retryable_cell: Arc<AtomicBool>,
    quota_protection_cell: Arc<parking_lot::RwLock<openproxy_types::config::QuotaProtectionConfig>>,
    pii_state_cell: Arc<parking_lot::RwLock<PiiRuntimeState>>,
    modality_routing_cell: Arc<parking_lot::RwLock<openproxy_types::config::ModalityRoutingConfig>>,
    error_masking_cell: Arc<parking_lot::RwLock<openproxy_types::config::TargetErrorMaskingConfig>>,
    notifications_enabled_cell: Arc<AtomicBool>,
    selection_registry: Arc<openproxy_types::SelectionRegistry>,
    circuit_breaker: openproxy_pipeline::circuit_breaker::CircuitBreakerRegistry,
    predictive_limiter: Arc<openproxy_pipeline::PredictiveRateLimiter>,
    session_affinity: Arc<openproxy_pipeline::SessionAffinityRegistry>,
    message_threads: Arc<openproxy_pipeline::MessageThreadRegistry>,
    maintenance_cell: Arc<RwLock<openproxy_types::config::MaintenanceConfig>>,
    vacuum_status: Arc<RwLock<VacuumStatus>>,
    #[allow(dead_code)]
    backfill_status: Arc<RwLock<BackfillStatus>>,
    background_tx: tokio::sync::mpsc::Sender<openproxy_pipeline::worker::BackgroundJob>,
    usage_worker: Arc<openproxy_pipeline::worker::WorkerHandle>,
    supervisor: Arc<crate::background::BackgroundSupervisor>,
    api_key_cache:
        Arc<dashmap::DashMap<String, (Arc<openproxy_core::api_keys::ApiKey>, std::time::Instant)>>,
    api_key_cache_epoch: Arc<parking_lot::RwLock<u64>>,
    ws_tickets: Arc<WsTicketStore>,
    admin_limiter: Arc<crate::handlers::admin::auth::AdminAuthLimiter>,
    public_auth_limiter: Arc<crate::middleware::auth_throttle::AuthFailureLimiter>,
    oauth_states: Arc<crate::handlers::admin::oauth::OAuthStateStore>,
}

pub(super) struct PiiRuntimeState {
    config: Arc<openproxy_types::config::PiiConfig>,
    engine: Option<Arc<openproxy_pipeline::PiiEngine>>,
}

impl PiiRuntimeState {
    pub(super) fn from_config(config: openproxy_types::config::PiiConfig) -> Self {
        let engine = config
            .pii_enabled
            .then(|| Arc::new(openproxy_pipeline::PiiEngine::from_config(&config)));
        Self {
            config: Arc::new(config),
            engine,
        }
    }
}

/// VACUUM status reported to the dashboard.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct VacuumStatus {
    pub last_run: Option<String>,
    pub last_result: Option<String>,
    pub in_progress: bool,
    pub next_scheduled: Option<String>,
}

/// Boot-time backfill status reported to the dashboard.
#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct BackfillStatus {
    pub in_progress: bool,
    pub last_run: Option<String>,
    pub last_result: Option<String>,
    pub last_repriced: Option<usize>,
}

impl AppState {
    pub(crate) async fn touch_last_used_batched(
        &self,
        key: openproxy_types::ids::ApiKeyId,
    ) -> openproxy_types::Result<()> {
        self.last_used.touch(Arc::clone(&self.db_pool), key).await
    }
    #[cfg(feature = "payments")]
    pub(crate) fn checkout_batcher(&self) -> &crate::handlers::checkout_batch::CheckoutBatcher {
        &self.checkout_batcher
    }
    #[cfg(feature = "payments")]
    pub(crate) fn delivery_batcher(&self) -> &crate::handlers::delivery_batch::DeliveryBatcher {
        &self.delivery_batcher
    }
    pub(crate) fn read_flights(&self) -> Arc<read_flights::ReadFlights> {
        Arc::clone(&self.read_flights)
    }
    pub async fn shutdown_usage_worker(&self) -> openproxy_types::Result<()> {
        self.discovery_scheduler.cancel();
        self.supervisor.shutdown();
        self.discovery_scheduler.shutdown_and_wait().await;
        self.supervisor.shutdown_and_wait().await;
        self.usage_worker.shutdown().await
    }

    pub async fn usage_worker_stats(
        &self,
    ) -> openproxy_types::Result<openproxy_pipeline::worker::WorkerStats> {
        self.usage_worker.stats().await
    }

    /// Reserve bounded capacity, durably admit the row with backpressure, then wake the worker.
    pub async fn enqueue_usage(
        &self,
        job: openproxy_pipeline::worker::BackgroundJob,
    ) -> openproxy_types::Result<()> {
        let writer = self.db_pool().writer_arc();
        openproxy_pipeline::worker::enqueue_with_backpressure(
            &writer,
            &self.background_tx,
            job,
            Some(self.usage_worker.coordinator().as_ref()),
        )
        .await
    }

    /// Retrieve an active API key from the fast in-memory cache if not expired.
    pub fn get_cached_api_key(
        &self,
        key_hash: &str,
    ) -> Option<Arc<openproxy_core::api_keys::ApiKey>> {
        let entry = self.api_key_cache.get(key_hash)?;
        if std::time::Instant::now() < entry.1 {
            Some(Arc::clone(&entry.0))
        } else {
            None
        }
    }

    pub const MAX_API_KEY_CACHE_ENTRIES: usize = 5000;

    /// Insert or refresh a validated API key in the in-memory cache (60s TTL).
    /// Bounded to 5,000 entries: expired keys are pruned first, then oldest-first.
    fn insert_api_key_cache_entry(&self, key: Arc<openproxy_core::api_keys::ApiKey>) {
        if !self.api_key_cache.contains_key(&key.key_hash)
            && self.api_key_cache.len() >= Self::MAX_API_KEY_CACHE_ENTRIES
        {
            self.prune_api_key_cache();
            if self.api_key_cache.len() >= Self::MAX_API_KEY_CACHE_ENTRIES {
                let excess = self.api_key_cache.len() - Self::MAX_API_KEY_CACHE_ENTRIES + 1;
                let mut entries: Vec<(std::time::Instant, String)> = self
                    .api_key_cache
                    .iter()
                    .map(|entry| (entry.value().1, entry.key().clone()))
                    .collect();
                entries.sort_unstable_by_key(|(exp, _)| *exp);
                for (_, k) in entries.into_iter().take(excess) {
                    self.api_key_cache.remove(&k);
                }
            }
        }
        let now = std::time::Instant::now();
        let ttl = std::time::Duration::from_secs(60);
        self.api_key_cache
            .insert(key.key_hash.clone(), (key, now + ttl));
    }

    /// Current generation counter for `api_key_cache` invalidations.
    pub fn api_key_cache_epoch(&self) -> u64 {
        *self.api_key_cache_epoch.read()
    }

    /// Insert or refresh a cached API key only if no invalidation occurred since `expected_epoch`.
    /// Holds the shared epoch read lock across the check and map insert so a concurrent
    /// `invalidate_api_key_cache` (which acquires the write lock) cannot interleave.
    pub fn cache_api_key_if_epoch(
        &self,
        key: Arc<openproxy_core::api_keys::ApiKey>,
        expected_epoch: u64,
    ) {
        let epoch = self.api_key_cache_epoch.read();
        if *epoch == expected_epoch {
            self.insert_api_key_cache_entry(key);
        }
    }

    /// Invalidate one or all cached API keys upon mutations (create/update/revoke/delete).
    /// Acquires the exclusive epoch write lock to serialize against in-flight cache inserts.
    pub fn invalidate_api_key_cache(&self, key_hash: Option<&str>) {
        let mut epoch = self.api_key_cache_epoch.write();
        *epoch = epoch.wrapping_add(1);
        if let Some(hash) = key_hash {
            self.api_key_cache.remove(hash);
        } else {
            self.api_key_cache.clear();
        }
    }

    /// Prune expired entries from the API key in-memory cache.
    pub fn prune_api_key_cache(&self) -> usize {
        let now = std::time::Instant::now();
        let mut pruned = 0;
        self.api_key_cache.retain(|_, (_, exp)| {
            if now < *exp {
                true
            } else {
                pruned += 1;
                false
            }
        });
        if self.api_key_cache.len().saturating_mul(4) < self.api_key_cache.capacity() {
            self.api_key_cache.shrink_to_fit();
        }
        pruned
    }

    /// Borrow application services.
    pub fn services(&self) -> &crate::services::Services {
        &self.services
    }

    /// Borrow the parsed configuration.
    pub fn config(&self) -> &AppConfig {
        &self.config
    }

    /// Borrow the SQLite connection pool.
    pub fn db_pool(&self) -> &Arc<db::DbPool> {
        &self.db_pool
    }

    /// Single-use tickets for the `/admin/ws` handshake (see [`WsTicketStore`]).
    pub fn ws_tickets(&self) -> &WsTicketStore {
        &self.ws_tickets
    }

    /// Borrow the per-key rate limiter.
    pub fn rate_limiter(&self) -> &(dyn openproxy_core::rate_limit::RateLimiter + 'static) {
        self.rate_limiter.as_ref()
    }

    /// Per-IP admission control for the checkout surface (payments only).
    #[cfg(feature = "payments")]
    pub fn checkout_admission(&self) -> &crate::handlers::credits_gateway::CheckoutAdmission {
        self.checkout_admission.as_ref()
    }

    /// Per-key concurrent-request limiter (OP-03).
    pub fn inflight_limiter(&self) -> &openproxy_core::rate_limit::InFlightLimiter {
        self.inflight_limiter.as_ref()
    }

    /// Proxy-wide shared budget of estimated in-flight request bytes.
    pub fn inflight_byte_budget(&self) -> &openproxy_core::rate_limit::InFlightByteBudget {
        self.inflight_byte_budget.as_ref()
    }

    /// Live per-key concurrency cap.
    pub fn max_concurrent_per_key(&self) -> usize {
        self.inflight_limiter.max_concurrent_per_key()
    }

    /// Live proxy-wide concurrency cap.
    pub fn max_concurrent_global(&self) -> usize {
        self.inflight_limiter.max_concurrent_global()
    }

    /// Requests currently in flight across every key.
    pub fn global_in_flight(&self) -> usize {
        self.inflight_limiter.global_active()
    }

    /// Retune the per-key concurrency cap without a restart.
    pub fn set_max_concurrent_per_key(&self, max: usize) {
        self.inflight_limiter.set_max_concurrent_per_key(max);
    }

    /// Retune the proxy-wide concurrency cap without a restart.
    pub fn set_max_concurrent_global(&self, max: usize) {
        self.inflight_limiter.set_max_concurrent_global(max);
    }

    /// Admin auth throttle + per-key WS stream cap (OP-27).
    pub fn admin_limiter(&self) -> &crate::handlers::admin::auth::AdminAuthLimiter {
        self.admin_limiter.as_ref()
    }

    /// Per-IP throttle for failed authentications on the public `/v1` API.
    pub fn public_auth_limiter(&self) -> &crate::middleware::auth_throttle::AuthFailureLimiter {
        self.public_auth_limiter.as_ref()
    }

    /// Shared handle to the admin limiter (for WS guards that must outlive the
    /// borrow, OP-27).
    pub fn admin_limiter_arc(&self) -> Arc<crate::handlers::admin::auth::AdminAuthLimiter> {
        Arc::clone(&self.admin_limiter)
    }

    /// Server-side OAuth state validation store (OP-19).
    pub fn oauth_states(&self) -> &crate::handlers::admin::oauth::OAuthStateStore {
        self.oauth_states.as_ref()
    }

    /// Borrow the master encryption key.
    pub fn master_key(&self) -> &Arc<MasterKey> {
        &self.master_key
    }

    /// Snapshot the registry of provider adapters.
    pub fn adapters(&self) -> Arc<Vec<adapters::ProviderAdapterEnum>> {
        Arc::clone(&self.adapters.read())
    }

    /// Rebuild the in-memory adapter registry from scratch.
    pub async fn rebuild_adapters(&self) -> Result<(), openproxy_types::CoreError> {
        let pool = Arc::clone(&self.db_pool);
        let new_adapters = tokio::task::spawn_blocking(move || Self::load_adapters(&pool))
            .await
            .map_err(|e| {
                openproxy_types::CoreError::Internal(format!(
                    "rebuild_adapters: spawn_blocking join: {e}"
                ))
            })??;
        *self.adapters.write() = Arc::new(new_adapters);
        Ok(())
    }

    fn load_adapters(
        db_pool: &Arc<db::DbPool>,
    ) -> Result<Vec<adapters::ProviderAdapterEnum>, openproxy_types::CoreError> {
        let mut new_adapters: Vec<adapters::ProviderAdapterEnum> = adapters::builtin_adapters();
        let all_providers = {
            let w = db_pool.writer();
            openproxy_core::providers::list(&w).map_err(|e| {
                openproxy_types::CoreError::Internal(format!(
                    "rebuild_adapters: list providers: {e}"
                ))
            })
        }?;
        for p in &all_providers {
            // Un integrado conserva su endpoint y protocolo definidos en código.
            // Solo los providers custom obtienen su endpoint de la DB.
            if let Some(adapter) = new_adapters.iter_mut().find(|a| a.id() == &p.id) {
                if let Some(ref json_str) = p.extra_headers_json
                    && let Ok(map) =
                        serde_json::from_str::<std::collections::BTreeMap<String, String>>(json_str)
                {
                    adapter.append_extra_headers(map.into_iter().collect());
                }
                // Per-provider loopback opt-in (migration 000135) applies to
                // built-in adapters too, not only Custom ones: without this the
                // column is dead weight for every provider backed by code.
                if let Some(cfg) = adapter.config_mut() {
                    cfg.allow_loopback = p.allow_loopback;
                    cfg.predictive_rate_limit_enabled = p.predictive_rate_limit_enabled;
                }
                if p.stream_mode.as_ref() != "auto" {
                    adapter.append_extra_headers(vec![(
                        "x-openproxy-stream-mode".into(),
                        p.stream_mode.to_string(),
                    )]);
                }
                if p.prompt_cache_ttl.as_ref() != "auto" {
                    adapter.append_extra_headers(vec![(
                        "x-openproxy-prompt-cache-ttl".into(),
                        p.prompt_cache_ttl.to_string(),
                    )]);
                }
            } else {
                new_adapters.push(adapters::ProviderAdapterEnum::Custom(Box::new(
                    adapters::CustomAdapter::from_provider_row(p),
                )));
            }
        }
        Ok(new_adapters)
    }

    pub fn upstream_client(&self) -> &Arc<UpstreamClient> {
        &self.upstream_client
    }

    pub fn oauth_provider_registry(&self) -> Arc<oauth::OAuthProviderRegistry> {
        Arc::clone(&self.oauth_provider_registry)
    }

    pub fn supervisor(&self) -> &Arc<crate::background::BackgroundSupervisor> {
        &self.supervisor
    }

    pub fn discovery_scheduler(&self) -> &Arc<DiscoveryScheduler> {
        &self.discovery_scheduler
    }

    pub fn usage_tx(
        &self,
    ) -> tokio::sync::broadcast::Sender<openproxy_types::usage::RecentUsageRow> {
        tokio::sync::broadcast::Sender::clone(&self.usage_tx)
    }

    pub fn stage_tx(&self) -> tokio::sync::broadcast::Sender<openproxy_types::usage::StageEvent> {
        tokio::sync::broadcast::Sender::clone(&self.stage_tx)
    }

    pub fn models_refreshed_tx(
        &self,
    ) -> tokio::sync::broadcast::Sender<openproxy_types::models::ModelsRefreshedEvent> {
        tokio::sync::broadcast::Sender::clone(&self.models_refreshed_tx)
    }

    pub fn record_bodies_and_flags(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.record_bodies_and_headers)
    }

    pub fn is_recording(&self) -> bool {
        self.record_bodies_and_headers
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn set_recording(&self, enabled: bool) {
        self.record_bodies_and_headers
            .store(enabled, std::sync::atomic::Ordering::Release);
        if enabled {
            self.recording_dirty
                .store(true, std::sync::atomic::Ordering::Release);
        }
    }

    pub fn recording_ttl_secs(&self) -> i64 {
        *self.recording_ttl_secs_cell.read()
    }

    pub fn set_recording_ttl_secs(&self, secs: i64) {
        *self.recording_ttl_secs_cell.write() = secs;
    }

    pub fn timeouts(&self) -> openproxy_types::config::TimeoutsConfig {
        *self.timeouts_cell.read()
    }

    pub fn compression_mode(&self) -> openproxy_compression::CompressionMode {
        *self.compression_mode_cell.read()
    }

    pub fn set_compression_mode(&self, mode: openproxy_compression::CompressionMode) {
        *self.compression_mode_cell.write() = mode;
    }

    pub fn set_timeouts(&self, t: openproxy_types::config::TimeoutsConfig) {
        let mut cell = self.timeouts_cell.write();
        *cell = t;
    }

    pub fn idle_chunk_retryable(&self) -> bool {
        self.idle_chunk_retryable_cell
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn set_idle_chunk_retryable(&self, val: bool) {
        self.idle_chunk_retryable_cell
            .store(val, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn quota_protection(&self) -> openproxy_types::config::QuotaProtectionConfig {
        self.quota_protection_cell.read().clone()
    }

    pub fn set_quota_protection(&self, config: openproxy_types::config::QuotaProtectionConfig) {
        *self.quota_protection_cell.write() = config;
    }

    pub fn pii_config(&self) -> openproxy_types::config::PiiConfig {
        (*self.pii_state_cell.read().config).clone()
    }

    pub fn pii_config_arc(&self) -> Arc<openproxy_types::config::PiiConfig> {
        Arc::clone(&self.pii_state_cell.read().config)
    }

    pub fn pii_engine(&self) -> Option<Arc<openproxy_pipeline::PiiEngine>> {
        self.pii_state_cell.read().engine.as_ref().map(Arc::clone)
    }

    pub fn set_pii_config(&self, mut config: openproxy_types::config::PiiConfig) {
        let mut seen = std::collections::HashSet::with_capacity(config.pii_entities.len());
        config.pii_entities.retain(|e| seen.insert(*e));
        *self.pii_state_cell.write() = PiiRuntimeState::from_config(config);
    }

    pub fn modality_routing(&self) -> openproxy_types::config::ModalityRoutingConfig {
        self.modality_routing_cell.read().to_owned()
    }

    pub fn set_modality_routing(&self, config: openproxy_types::config::ModalityRoutingConfig) {
        *self.modality_routing_cell.write() = config;
    }

    pub fn error_masking(&self) -> openproxy_types::config::TargetErrorMaskingConfig {
        *self.error_masking_cell.read()
    }

    pub fn set_error_masking(&self, config: openproxy_types::config::TargetErrorMaskingConfig) {
        *self.error_masking_cell.write() = config;
    }

    pub fn notifications_enabled(&self) -> bool {
        self.notifications_enabled_cell
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn set_notifications_enabled(&self, enabled: bool) {
        self.notifications_enabled_cell
            .store(enabled, std::sync::atomic::Ordering::Relaxed);
        openproxy_core::notifications::set_enabled(enabled);
    }

    pub fn selection_registry(&self) -> Arc<openproxy_types::SelectionRegistry> {
        Arc::clone(&self.selection_registry)
    }

    pub fn circuit_breaker(&self) -> openproxy_pipeline::circuit_breaker::CircuitBreakerRegistry {
        self.circuit_breaker.clone()
    }

    pub fn backfill_status(&self) -> BackfillStatus {
        self.backfill_status.read().clone()
    }

    pub fn predictive_limiter(&self) -> Arc<openproxy_pipeline::PredictiveRateLimiter> {
        Arc::clone(&self.predictive_limiter)
    }

    pub fn session_affinity(&self) -> Arc<openproxy_pipeline::SessionAffinityRegistry> {
        Arc::clone(&self.session_affinity)
    }

    pub fn message_threads(&self) -> Arc<openproxy_pipeline::MessageThreadRegistry> {
        Arc::clone(&self.message_threads)
    }

    pub fn background_tx(
        &self,
    ) -> tokio::sync::mpsc::Sender<openproxy_pipeline::worker::BackgroundJob> {
        tokio::sync::mpsc::Sender::clone(&self.background_tx)
    }

    pub fn usage_worker(&self) -> &Arc<openproxy_pipeline::worker::WorkerHandle> {
        &self.usage_worker
    }

    pub fn maintenance_config(&self) -> openproxy_types::config::MaintenanceConfig {
        self.maintenance_cell.read().clone()
    }

    pub fn set_maintenance_config(&self, cfg: openproxy_types::config::MaintenanceConfig) {
        *self.maintenance_cell.write() = cfg;
    }

    pub fn vacuum_status(&self) -> VacuumStatus {
        self.vacuum_status.read().clone()
    }

    pub fn set_vacuum_in_progress(&self, in_progress: bool) {
        self.vacuum_status.write().in_progress = in_progress;
    }

    pub fn record_vacuum_result(&self, result: &str) {
        let mut st = self.vacuum_status.write();
        st.in_progress = false;
        st.last_run = Some(chrono::Utc::now().to_rfc3339());
        st.last_result = Some(result.to_string());
    }

    /// Reload runtime configuration cells from the `app_config` SQLite table.
    pub fn reload_runtime_config(&self, conn: &rusqlite::Connection) {
        if let Ok(Some(timeouts)) = db::app_config::load_timeouts_override_from_db(conn) {
            self.set_timeouts(timeouts);
        }
        if let Ok(Some(ttl)) = db::app_config::load_recording_ttl_from_db(conn) {
            self.set_recording_ttl_secs(ttl);
        }
        if let Ok(Some(comp)) = db::app_config::load_compression_override_from_db(conn) {
            self.set_compression_mode(comp);
        }
        if let Ok(Some(qp)) = db::app_config::load_quota_protection_override_from_db(conn) {
            self.set_quota_protection(qp);
        }
        if let Ok(Some(idle)) = db::app_config::load_idle_chunk_retryable_from_db(conn) {
            self.set_idle_chunk_retryable(idle);
        }
        if let Ok(Some(pii)) = db::app_config::load_pii_config_from_db(conn) {
            self.set_pii_config(pii);
        }
        if let Ok(Some(modality)) = db::app_config::load_modality_routing_from_db(conn) {
            self.set_modality_routing(modality);
        }
        if let Ok(Some(masking)) = db::app_config::load_error_masking_from_db(conn) {
            self.set_error_masking(masking);
        }
        if let Ok(Some(notif)) = db::app_config::load_notifications_enabled_from_db(conn) {
            self.set_notifications_enabled(notif);
        }
        if let Ok(Some(max)) = db::app_config::load_max_concurrent_per_key_from_db(conn) {
            self.set_max_concurrent_per_key(max);
        }
        if let Ok(Some(max)) = db::app_config::load_max_concurrent_global_from_db(conn) {
            self.set_max_concurrent_global(max);
        }
        let mut maint_dirty = false;
        let mut maint = self.maintenance_config();
        if let Ok(Some(days)) = db::app_config::load_usage_retention_days_from_db(conn) {
            maint.usage_retention_days = days;
            maint_dirty = true;
        }
        if let Ok(Some(days)) =
            db::app_config::load_usage_daily_rollup_retention_days_from_db(conn)
        {
            maint.usage_daily_rollup_retention_days = days;
            maint_dirty = true;
        }
        if maint_dirty {
            self.set_maintenance_config(maint);
        }
    }
}
