//! Application state constructors (`new` and `for_test`).

use super::background::{
    SpawnBackgroundTasksArgs, spawn_background_tasks, spawn_memory_cleanup,
    spawn_rate_limiter_cleanup, start_discovery_scheduler,
};
use super::init::{BootOverrides, init_database, run_database_maintenance};
use super::{AppState, AppStateInner, BackfillStatus, PiiRuntimeState, VacuumStatus};
use openproxy_adapters::adapters;
use openproxy_adapters::upstream::UpstreamClient;
use openproxy_core::{AppConfig, discovery_scheduler, oauth, usage};
use openproxy_db as db;
use openproxy_db::MasterKey;
use parking_lot::RwLock;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

struct AssembleStateArgs {
    config: AppConfig,
    db_pool: Arc<db::DbPool>,
    master_key: Arc<MasterKey>,
    adapters: Arc<RwLock<Arc<Vec<adapters::ProviderAdapterEnum>>>>,
    recording_ttl_secs: i64,
    idle_chunk_retryable: bool,
    compression_mode: openproxy_compression::CompressionMode,
    notifications_enabled: bool,
    max_concurrent_per_key: usize,
    max_concurrent_global: usize,
    maintenance_config: openproxy_types::config::MaintenanceConfig,
    use_test_discovery: bool,
    spawn_smart_warmup: bool,
}

impl AppState {
    fn assemble(args: AssembleStateArgs) -> Self {
        let usage_tx = usage::init_usage_broadcast();
        let stage_tx = usage::init_stage_broadcast();
        let models_refreshed_tx = openproxy_core::models::init_models_refreshed_broadcast();
        openproxy_core::notifications::init_broadcast();

        let record_bodies_and_headers = Arc::new(AtomicBool::new(false));
        let recording_dirty = Arc::new(AtomicBool::new(false));
        let recording_ttl_secs_cell = Arc::new(RwLock::new(args.recording_ttl_secs));
        let idle_chunk_retryable_cell = Arc::new(AtomicBool::new(args.idle_chunk_retryable));
        let compression_mode_cell = Arc::new(RwLock::new(args.compression_mode));
        let quota_protection_cell = Arc::new(RwLock::new(args.config.quota_protection.clone()));
        let pii_state_cell = Arc::new(RwLock::new(PiiRuntimeState::from_config(
            args.config.pii.clone(),
        )));
        let modality_routing_cell = Arc::new(RwLock::new(args.config.modality_routing));
        let error_masking_cell = Arc::new(RwLock::new(args.config.error_masking));
        let notifications_enabled_cell = Arc::new(AtomicBool::new(args.notifications_enabled));

        let maintenance_cell = Arc::new(RwLock::new(args.maintenance_config));
        let vacuum_status = Arc::new(RwLock::new(VacuumStatus::default()));
        let backfill_status = Arc::new(RwLock::new(BackfillStatus::default()));
        let upstream_client = UpstreamClient::new();
        let oauth_provider_registry = Arc::new(oauth::OAuthProviderRegistry::builtin());
        let supervisor = Arc::new(crate::background::BackgroundSupervisor::new());

        spawn_background_tasks(
            &supervisor,
            SpawnBackgroundTasksArgs {
                db_pool: Arc::clone(&args.db_pool),
                config: args.config.clone(),
                recording_ttl_secs_cell: Arc::clone(&recording_ttl_secs_cell),
                record_bodies_and_headers: Arc::clone(&record_bodies_and_headers),
                recording_dirty: Arc::clone(&recording_dirty),
                maintenance_cell: Arc::clone(&maintenance_cell),
                vacuum_status: Arc::clone(&vacuum_status),
                backfill_status: Arc::clone(&backfill_status),
                master_key: Arc::clone(&args.master_key),
                adapters: Arc::clone(&args.adapters),
                upstream_client: Arc::clone(&upstream_client),
                oauth_provider_registry: Arc::clone(&oauth_provider_registry),
            },
        );

        let discovery_scheduler = if args.use_test_discovery {
            let adapters_snapshot = Arc::clone(&args.adapters.read());
            Arc::new(discovery_scheduler::start(
                Arc::clone(&args.db_pool),
                Arc::clone(&args.master_key),
                Arc::clone(&adapters_snapshot),
                Arc::clone(&upstream_client),
                openproxy_core::discovery_scheduler::DiscoverySchedulerConfig {
                    interval_secs: 3_600,
                    initial_stagger_secs: 0,
                },
            ))
        } else {
            Arc::new(start_discovery_scheduler(
                Arc::clone(&args.db_pool),
                Arc::clone(&args.master_key),
                &args.adapters,
                Arc::clone(&upstream_client),
            ))
        };

        if args.spawn_smart_warmup {
            supervisor.spawn(crate::background::scheduler_services::SmartWarmupService {
                db_pool: Arc::clone(&args.db_pool),
                config: args.config.clone(),
                upstream_client: Arc::clone(&upstream_client),
                master_key: Arc::clone(&args.master_key),
            });
        }

        let timeouts_initial = args.config.timeouts;
        let rate_limiter_config = openproxy_core::rate_limit::RateLimitConfig {
            max_requests: args.config.server.rate_limit_requests_per_minute,
            ..Default::default()
        };
        let rate_limiter: Arc<dyn openproxy_core::rate_limit::RateLimiter> = Arc::new(
            openproxy_core::rate_limit::SlidingWindowRateLimiter::new(rate_limiter_config),
        );
        let inflight_limiter = Arc::new(
            openproxy_core::rate_limit::InFlightLimiter::with_global_limit(
                args.max_concurrent_per_key,
                args.max_concurrent_global,
            ),
        );
        let inflight_byte_budget_max = args
            .config
            .server
            .request_max_body_bytes
            .saturating_mul(8)
            .max(256 * 1024 * 1024);
        let inflight_byte_budget = Arc::new(openproxy_core::rate_limit::InFlightByteBudget::new(
            inflight_byte_budget_max,
        ));
        #[cfg(feature = "payments")]
        let checkout_admission = Arc::new(
            crate::handlers::credits_gateway::CheckoutAdmission::from_config(
                args.config.credits.as_ref(),
            ),
        );
        // The persisted overrides (if any) are applied by
        // `AppState::reload_runtime_config` once the DB is open, so a live
        // retune survives a restart without editing config.toml.
        spawn_rate_limiter_cleanup(&supervisor, Arc::clone(&rate_limiter));

        let selection_registry = Arc::new(openproxy_types::SelectionRegistry::new());
        let circuit_breaker = openproxy_pipeline::circuit_breaker::CircuitBreakerRegistry::new(
            &openproxy_types::config::CircuitBreakerConfig {
                failure_threshold: 5,
                unhealthy_duration_ms: 60_000,
            },
        );
        let predictive_limiter = Arc::new(openproxy_pipeline::PredictiveRateLimiter::new());
        let session_affinity = Arc::new(openproxy_pipeline::SessionAffinityRegistry::new());
        let message_threads = Arc::new(openproxy_pipeline::MessageThreadRegistry::new());
        let api_key_cache = Arc::new(dashmap::DashMap::new());
        let api_key_cache_epoch = Arc::new(parking_lot::RwLock::new(0));
        let read_flights = Arc::new(super::read_flights::ReadFlights::default());
        let ws_tickets = Arc::new(super::WsTicketStore::new());
        let admin_limiter = Arc::new(crate::handlers::admin::auth::AdminAuthLimiter::new());
        let public_auth_limiter = Arc::new(crate::middleware::auth_throttle::public_auth_limiter());
        let oauth_states = Arc::new(crate::handlers::admin::oauth::OAuthStateStore::new());
        spawn_memory_cleanup(
            &supervisor,
            crate::background::MemoryCleanupService {
                db_pool: Arc::clone(&args.db_pool),
                selection_registry: Arc::clone(&selection_registry),
                circuit_breaker: circuit_breaker.clone(),
                predictive_limiter: Arc::clone(&predictive_limiter),
                api_key_cache: Arc::clone(&api_key_cache),
                session_affinity: Arc::clone(&session_affinity),
                message_threads: Arc::clone(&message_threads),
                read_flights: Arc::clone(&read_flights),
                public_auth_limiter: Arc::clone(&public_auth_limiter),
                admin_limiter: Arc::clone(&admin_limiter),
                ws_tickets: Arc::clone(&ws_tickets),
                oauth_states: Arc::clone(&oauth_states),
                #[cfg(feature = "payments")]
                checkout_admission: Arc::clone(&checkout_admission),
            },
        );

        let (background_tx, background_rx) = tokio::sync::mpsc::channel(1024);
        let usage_worker = Arc::new(openproxy_pipeline::worker::spawn_worker(
            args.db_pool.writer_arc(),
            background_rx,
        ));
        let services = Arc::new(crate::services::Services::new(Arc::clone(&args.db_pool)));

        Self(Arc::new(AppStateInner {
            config: args.config,
            last_used: Arc::new(super::last_used::LastUsedBatcher::default()),
            #[cfg(feature = "payments")]
            checkout_batcher: crate::handlers::checkout_batch::CheckoutBatcher::new(Arc::clone(
                &args.db_pool,
            )),
            #[cfg(feature = "payments")]
            delivery_batcher: crate::handlers::delivery_batch::DeliveryBatcher::new(
                Arc::clone(&args.db_pool),
                Arc::clone(&args.master_key),
            ),
            db_pool: args.db_pool,
            master_key: args.master_key,
            services,
            read_flights,
            adapters: args.adapters,
            rate_limiter,
            inflight_limiter,
            inflight_byte_budget,
            #[cfg(feature = "payments")]
            checkout_admission,
            upstream_client,
            usage_tx,
            stage_tx,
            models_refreshed_tx,
            record_bodies_and_headers,
            recording_dirty,
            timeouts_cell: Arc::new(RwLock::new(timeouts_initial)),
            compression_mode_cell,
            recording_ttl_secs_cell,
            discovery_scheduler,
            oauth_provider_registry,
            idle_chunk_retryable_cell,
            quota_protection_cell,
            pii_state_cell,
            modality_routing_cell,
            error_masking_cell,
            notifications_enabled_cell,
            selection_registry,
            circuit_breaker,
            predictive_limiter,
            session_affinity,
            message_threads,
            maintenance_cell,
            vacuum_status,
            backfill_status,
            background_tx,
            usage_worker,
            supervisor,
            api_key_cache,
            api_key_cache_epoch,
            ws_tickets,
            admin_limiter,
            public_auth_limiter,
            oauth_states,
        }))
    }

    /// Build state from a fully-loaded config.
    pub fn new(config: AppConfig) -> anyhow::Result<Self> {
        let db_pool = Arc::new(init_database(&config)?);
        let mut config = config;
        let mut recording_ttl_secs = db::app_config::RECORDING_TTL_DEFAULT_SECS;
        let mut idle_chunk_retryable = db::app_config::IDLE_CHUNK_RETRYABLE_DEFAULT;
        let mut compression_mode = openproxy_compression::CompressionMode::Off;
        let mut notifications_enabled = db::app_config::NOTIFICATIONS_ENABLED_DEFAULT;
        let mut max_concurrent_per_key = openproxy_core::rate_limit::DEFAULT_MAX_CONCURRENT_PER_KEY;
        let mut max_concurrent_global = openproxy_core::rate_limit::DEFAULT_MAX_CONCURRENT_GLOBAL;

        run_database_maintenance(
            &mut db_pool.writer(),
            &mut BootOverrides {
                config: &mut config,
                recording_ttl_secs: &mut recording_ttl_secs,
                idle_chunk_retryable: &mut idle_chunk_retryable,
                compression_mode: &mut compression_mode,
                notifications_enabled: &mut notifications_enabled,
                max_concurrent_per_key: &mut max_concurrent_per_key,
                max_concurrent_global: &mut max_concurrent_global,
            },
        )?;

        openproxy_core::notifications::set_enabled(notifications_enabled);

        // OP-29: honor the configured encryption key source. `file` used to
        // be documented but silently ignored (env was always used).
        let master_key = Arc::new(match config.storage.encryption_key_source {
            openproxy_types::config::EncryptionKeySource::File => {
                let path = config.storage.encryption_key_file.clone().ok_or_else(|| {
                    anyhow::anyhow!(
                        "storage.encryption_key_source = \"file\" requires \
                         storage.encryption_key_file to be set"
                    )
                })?;
                MasterKey::from_file(&path)?
            }
            openproxy_types::config::EncryptionKeySource::Env => MasterKey::from_env()?,
        });

        // Security (audit H-10): adopt legacy plaintext-JSON
        // `oauth_provider_specific` rows into sealed blobs once at boot, so
        // the read path can stay fail-closed (a value that does not
        // authenticate as a blob is treated as absent, never trusted).
        {
            let (adopted, quarantined) = db::accounts::adopt_plaintext_oauth_provider_specific(
                &db_pool.writer(),
                &master_key,
            )?;
            if adopted > 0 || quarantined > 0 {
                tracing::info!(
                    adopted,
                    quarantined,
                    "oauth_provider_specific boot repair: legacy rows sealed, unreadable rows quarantined"
                );
            }
        }
        let initial_adapters = Self::load_adapters(&db_pool)?;
        let adapters: Arc<RwLock<Arc<Vec<adapters::ProviderAdapterEnum>>>> =
            Arc::new(RwLock::new(Arc::new(initial_adapters)));
        let maintenance_config = config.storage.maintenance.clone();

        let state = Self::assemble(AssembleStateArgs {
            config,
            db_pool: Arc::clone(&db_pool),
            master_key,
            adapters,
            recording_ttl_secs,
            idle_chunk_retryable,
            compression_mode,
            notifications_enabled,
            max_concurrent_per_key,
            max_concurrent_global,
            maintenance_config,
            use_test_discovery: false,
            spawn_smart_warmup: true,
        });

        // Immediate post-startup page trimming to release migration and seed burst memory.
        db_pool.shrink_memory();
        unsafe {
            libmimalloc_sys::mi_collect(true);
        }

        Ok(state)
    }

    /// Build a minimal `AppState` suitable for tests.
    pub fn for_test(
        config: AppConfig,
        db_pool: Arc<db::DbPool>,
        master_key: Arc<MasterKey>,
        adapters: Arc<RwLock<Arc<Vec<adapters::ProviderAdapterEnum>>>>,
    ) -> Self {
        Self::assemble(AssembleStateArgs {
            config,
            db_pool,
            master_key,
            adapters,
            recording_ttl_secs: db::app_config::RECORDING_TTL_DEFAULT_SECS,
            idle_chunk_retryable: db::app_config::IDLE_CHUNK_RETRYABLE_DEFAULT,
            compression_mode: openproxy_compression::CompressionMode::Off,
            notifications_enabled: db::app_config::NOTIFICATIONS_ENABLED_DEFAULT,
            max_concurrent_per_key: openproxy_core::rate_limit::DEFAULT_MAX_CONCURRENT_PER_KEY,
            max_concurrent_global: openproxy_core::rate_limit::DEFAULT_MAX_CONCURRENT_GLOBAL,
            maintenance_config: openproxy_types::config::MaintenanceConfig::default(),
            use_test_discovery: true,
            spawn_smart_warmup: false,
        })
    }
}
