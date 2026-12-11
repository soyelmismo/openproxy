//! Background task wiring and supervisor task scheduling.

use crate::background::client_contract::codex_runtime_refresh_service;
use crate::background::{claude_refresh_service, codebuddy_refresh_service};
use openproxy_adapters::adapters;
use openproxy_adapters::upstream::UpstreamClient;
use openproxy_core::discovery_scheduler::{self, DiscoveryScheduler};
use openproxy_db as db;
use openproxy_db::MasterKey;
use parking_lot::RwLock;
use std::sync::Arc;

pub(crate) struct SpawnBackgroundTasksArgs {
    pub(crate) db_pool: Arc<db::DbPool>,
    pub(crate) config: openproxy_core::AppConfig,
    pub(crate) recording_ttl_secs_cell: Arc<RwLock<i64>>,
    pub(crate) record_bodies_and_headers: Arc<std::sync::atomic::AtomicBool>,
    pub(crate) recording_dirty: Arc<std::sync::atomic::AtomicBool>,
    pub(crate) maintenance_cell: Arc<RwLock<openproxy_types::config::MaintenanceConfig>>,
    pub(crate) vacuum_status: Arc<RwLock<super::VacuumStatus>>,
    pub(crate) backfill_status: Arc<RwLock<super::BackfillStatus>>,
    pub(crate) master_key: Arc<MasterKey>,
    pub(crate) adapters: Arc<RwLock<Arc<Vec<adapters::ProviderAdapterEnum>>>>,
    pub(crate) upstream_client: Arc<UpstreamClient>,
    pub(crate) oauth_provider_registry: Arc<openproxy_core::oauth::OAuthProviderRegistry>,
}

/// Compuerta de auto-refresh de un contrato: activada por defecto, se
/// desactiva explícitamente con `0` o `false`.
fn contract_auto_refresh_enabled(env_key: &str) -> bool {
    !std::env::var(env_key).is_ok_and(|value| value == "0" || value == "false")
}

pub(crate) fn spawn_background_tasks(
    supervisor: &crate::background::BackgroundSupervisor,
    args: SpawnBackgroundTasksArgs,
) {
    let SpawnBackgroundTasksArgs {
        db_pool,
        config,
        recording_ttl_secs_cell,
        record_bodies_and_headers,
        recording_dirty,
        maintenance_cell,
        vacuum_status,
        backfill_status,
        master_key,
        adapters,
        upstream_client,
        oauth_provider_registry,
    } = args;

    // Refresco de los contratos de cliente (Claude Code, Codex, CodeBuddy):
    // un único ciclo compartido, un servicio por proveedor bajo el mismo
    // supervisor, con una compuerta de auto-refresh individual. En tests no
    // se arranca nada: nada de red ni capturas accidentales.
    if !cfg!(test) {
        // La generación activa de Codex (LKG en disco o semilla embebida)
        // queda cargada al arrancar, sin red: la primera petición no paga la
        // lectura y el refresher parte de un snapshot ya cargado.
        if let Err(error) =
            openproxy_adapters::client_contract::providers::codex_state::ensure_loaded()
        {
            tracing::warn!(
                %error,
                "failed to load Codex contract at startup; initial request will retry"
            );
        }
        if contract_auto_refresh_enabled("OPENPROXY_CLAUDE_CODE_PROFILE_AUTO_REFRESH") {
            supervisor.spawn(claude_refresh_service());
        }
        if contract_auto_refresh_enabled("OPENPROXY_CODEX_CONTRACT_AUTO_REFRESH") {
            supervisor.spawn(codex_runtime_refresh_service(Arc::clone(&upstream_client)));
        }
        if contract_auto_refresh_enabled("OPENPROXY_CODEBUDDY_CONTRACT_AUTO_REFRESH") {
            supervisor.spawn(codebuddy_refresh_service(Arc::clone(&upstream_client)));
        }
    }

    // Boot backfill: provider seed + repricing + bootstrap key. First
    // tick fires immediately so the dashboard sees a "backfilling"
    // banner rather than waiting for the interval. We use a 6h cadence
    // on subsequent passes so pricing drift after a models.dev sync is
    // picked up.
    supervisor.spawn(crate::background::BackfillService {
        db_pool: Arc::clone(&db_pool),
        backfill_status: Arc::clone(&backfill_status),
        interval: std::time::Duration::from_hours(6),
    });

    supervisor.spawn(crate::background::CooldownPrunerService {
        db_pool: Arc::clone(&db_pool),
        interval: std::time::Duration::from_mins(1),
    });

    supervisor.spawn(crate::background::RecordingTtlPrunerService {
        db_pool: Arc::clone(&db_pool),
        recording_ttl_secs_cell,
        record_bodies_and_headers,
        recording_dirty,
        interval: std::time::Duration::from_mins(1),
    });

    supervisor.spawn(crate::background::OAuthRefreshService {
        db_pool: Arc::clone(&db_pool),
        master_key: Arc::clone(&master_key),
        upstream_client: Arc::clone(&upstream_client),
        oauth_provider_registry: Arc::clone(&oauth_provider_registry),
    });

    let models_dev_enabled =
        std::env::var("MODELS_DEV_SYNC_ENABLED").is_ok_and(|v| v == "1" || v == "true");
    if models_dev_enabled {
        let interval_secs: u64 = std::env::var("MODELS_DEV_SYNC_INTERVAL_SECS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(86_400);
        supervisor.spawn(crate::background::ModelsDevSyncService {
            db_pool: Arc::clone(&db_pool),
            upstream_client: Arc::clone(&upstream_client),
            interval_secs,
        });
    }

    // Credits: on-chain watcher + expiry/self-audit. Only when credits are
    // configured (None = credits disabled entirely) AND the build has the
    // payments feature; in a public build the whole subsystem is absent.
    #[cfg(feature = "payments")]
    if let Some(credits_config) = config.credits.clone() {
        supervisor.spawn(crate::background::credits_watcher::CreditsWatcherService {
            db_pool: Arc::clone(&db_pool),
            config: credits_config,
            master_key: Arc::clone(&master_key),
            upstream_client: Arc::clone(&upstream_client),
        });
        supervisor.spawn(crate::background::credits_watcher::CreditsExpiryService {
            db_pool: Arc::clone(&db_pool),
            interval: std::time::Duration::from_mins(1),
        });
        // Maintenance sweep: keys idle for 6 months are deleted daily.
        supervisor.spawn(crate::background::credits_watcher::CreditsSweepService {
            db_pool: Arc::clone(&db_pool),
            interval: std::time::Duration::from_hours(24),
        });
    }

    supervisor.spawn(crate::background::QuotaSyncService {
        db_pool: Arc::clone(&db_pool),
        config,
        upstream_client: Arc::clone(&upstream_client),
        master_key: Arc::clone(&master_key),
        adapters: Arc::clone(&adapters),
        oauth_provider_registry: Arc::clone(&oauth_provider_registry),
    });

    supervisor.spawn(crate::background::MiniMaxCheckinService {
        db_pool: Arc::clone(&db_pool),
        upstream_client: Arc::clone(&upstream_client),
        master_key: Arc::clone(&master_key),
        oauth_provider_registry: Arc::clone(&oauth_provider_registry),
    });

    supervisor.spawn(crate::background::AutoClawCheckinService {
        db_pool: Arc::clone(&db_pool),
        upstream_client: Arc::clone(&upstream_client),
        master_key: Arc::clone(&master_key),
        oauth_provider_registry: Arc::clone(&oauth_provider_registry),
    });

    let proxy_validation_lock = Arc::new(tokio::sync::Mutex::new(()));
    supervisor.spawn(crate::background::FreeProxiesSyncService {
        db_pool: Arc::clone(&db_pool),
        validation_lock: Arc::clone(&proxy_validation_lock),
    });

    supervisor.spawn(crate::background::FreeProxiesValidatorService {
        db_pool: Arc::clone(&db_pool),
        validation_lock: proxy_validation_lock,
    });

    supervisor.spawn(crate::background::MaintenanceVacuumService {
        db_pool,
        maintenance_cell,
        vacuum_status,
    });
}

pub(crate) fn start_discovery_scheduler(
    db_pool: Arc<openproxy_db::DbPool>,
    master_key: Arc<openproxy_db::secrets::MasterKey>,
    adapters: &Arc<RwLock<Arc<Vec<openproxy_adapters::adapters::ProviderAdapterEnum>>>>,
    upstream_client: Arc<openproxy_adapters::upstream::UpstreamClient>,
) -> DiscoveryScheduler {
    let adapters_clone = Arc::clone(&adapters.read());
    discovery_scheduler::start(
        db_pool,
        master_key,
        adapters_clone,
        upstream_client,
        openproxy_core::discovery_scheduler::DiscoverySchedulerConfig::default(),
    )
}

pub(crate) fn spawn_rate_limiter_cleanup(
    supervisor: &crate::background::BackgroundSupervisor,
    rate_limiter: Arc<dyn openproxy_core::rate_limit::RateLimiter>,
) {
    supervisor.spawn(crate::background::RateLimiterCleanupService {
        rate_limiter,
        interval: std::time::Duration::from_mins(5),
    });
}

pub(crate) fn spawn_memory_cleanup(
    supervisor: &crate::background::BackgroundSupervisor,
    service: crate::background::MemoryCleanupService,
) {
    supervisor.spawn(service);
}

#[cfg(test)]
#[path = "../../tests/unit/state__background.rs"]
mod tests;
