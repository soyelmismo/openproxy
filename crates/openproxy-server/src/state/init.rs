//! Database initialization, maintenance, schema migrations, and boot backfills.

use openproxy_db::conn::WriterGuard;

/// Mutable boot state hydrated from persisted `app_config` rows.
///
/// Grouping the overrides keeps the hydration chain below clippy's argument
/// budget without hiding any of the values behind a global.
pub(crate) struct BootOverrides<'a> {
    pub config: &'a mut openproxy_core::AppConfig,
    pub recording_ttl_secs: &'a mut i64,
    pub idle_chunk_retryable: &'a mut bool,
    pub compression_mode: &'a mut openproxy_compression::CompressionMode,
    pub notifications_enabled: &'a mut bool,
    pub max_concurrent_per_key: &'a mut usize,
    pub max_concurrent_global: &'a mut usize,
}

pub(crate) fn init_database(
    config: &openproxy_core::AppConfig,
) -> anyhow::Result<openproxy_db::DbPool> {
    let path = config.expanded_database_path();
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    Ok(openproxy_db::DbPool::open_with_options(
        &path,
        config.storage.reader_count,
        config.storage.synchronous,
    )?)
}

/// Migrations and persisted-config hydration run inline at boot because the rest
/// of `AppState::new` (load_adapters, supervisor wiring, …) needs a current
/// schema. The slow backfill (provider re-pricing + `backfill_usage_pricing`
/// full-table scan) is deferred to [`crate::background::BackfillService`] so the
/// listener socket can bind immediately.
pub(crate) fn run_database_maintenance(
    w: &mut WriterGuard<'_>,
    overrides: &mut BootOverrides<'_>,
) -> anyhow::Result<()> {
    openproxy_db::migrations::run(w)?;
    load_persisted_config_overrides(w, overrides)?;
    Ok(())
}

fn load_persisted_timeouts(
    w: &WriterGuard<'_>,
    config: &mut openproxy_core::AppConfig,
) -> anyhow::Result<()> {
    if let Some(override_cfg) = openproxy_db::app_config::load_timeouts_override_from_db(w)? {
        tracing::info!(
            connect_ms = override_cfg.connect_ms,
            request_send_ms = override_cfg.request_send_ms,
            ttft_ms = override_cfg.ttft_ms,
            idle_chunk_ms = override_cfg.idle_chunk_ms,
            total_ms = override_cfg.total_ms,
            "loaded persisted timeouts override from app_config"
        );
        config.timeouts = override_cfg;
    }
    Ok(())
}

fn load_persisted_runtime_flags(
    w: &WriterGuard<'_>,
    recording_ttl_secs: &mut i64,
    idle_chunk_retryable: &mut bool,
    notifications_enabled: &mut bool,
) -> anyhow::Result<()> {
    if let Some(ttl) = openproxy_db::app_config::load_recording_ttl_from_db(w)? {
        *recording_ttl_secs = ttl;
    }
    tracing::info!(
        recording_ttl_secs = *recording_ttl_secs,
        "loaded recording TTL from app_config (default 300s)"
    );

    if let Some(val) = openproxy_db::app_config::load_idle_chunk_retryable_from_db(w)? {
        *idle_chunk_retryable = val;
    }
    tracing::info!(
        idle_chunk_retryable = *idle_chunk_retryable,
        "loaded idle_chunk_retryable from app_config (default false)"
    );

    if let Some(val) = openproxy_db::app_config::load_notifications_enabled_from_db(w)? {
        *notifications_enabled = val;
    }
    tracing::info!(
        notifications_enabled = *notifications_enabled,
        "loaded notifications_enabled from app_config (default true)"
    );
    Ok(())
}

fn load_persisted_compression_and_quota(
    w: &WriterGuard<'_>,
    config: &mut openproxy_core::AppConfig,
    compression_mode: &mut openproxy_compression::CompressionMode,
) -> anyhow::Result<()> {
    if let Some(mode) = openproxy_db::app_config::load_compression_override_from_db(w)? {
        tracing::info!(
            ?mode,
            "loaded persisted compression override from app_config"
        );
        *compression_mode = mode;
    } else {
        tracing::info!(
            ?compression_mode,
            "no persisted compression override; using config default"
        );
    }

    if let Some(quota_cfg) = openproxy_db::app_config::load_quota_protection_override_from_db(w)? {
        tracing::info!(
            enabled = quota_cfg.enabled,
            threshold_percentage = quota_cfg.threshold_percentage,
            "loaded persisted quota_protection override from app_config"
        );
        config.quota_protection = quota_cfg;
    }

    if let Some(pii_cfg) = openproxy_db::app_config::load_pii_config_from_db(w)? {
        tracing::info!(
            pii_enabled = pii_cfg.pii_enabled,
            pii_reversible = pii_cfg.pii_reversible,
            "loaded persisted pii config override from app_config"
        );
        config.pii = pii_cfg;
    }
    Ok(())
}

fn load_persisted_config_overrides(
    w: &WriterGuard<'_>,
    overrides: &mut BootOverrides<'_>,
) -> anyhow::Result<()> {
    load_persisted_timeouts(w, overrides.config)?;
    load_persisted_runtime_flags(
        w,
        overrides.recording_ttl_secs,
        overrides.idle_chunk_retryable,
        overrides.notifications_enabled,
    )?;
    load_persisted_compression_and_quota(w, overrides.config, overrides.compression_mode)?;
    load_persisted_concurrency_caps(
        w,
        overrides.max_concurrent_per_key,
        overrides.max_concurrent_global,
    )?;
    load_persisted_maintenance_retention(w, overrides.config)?;
    Ok(())
}

/// Hydrate persisted usage retention settings from `app_config` so changes
/// made via `PUT /admin/api/config/maintenance` survive server restarts.
fn load_persisted_maintenance_retention(
    w: &WriterGuard<'_>,
    config: &mut openproxy_core::AppConfig,
) -> anyhow::Result<()> {
    if let Some(days) = openproxy_db::app_config::load_usage_retention_days_from_db(w)? {
        config.storage.maintenance.usage_retention_days = days;
    }
    if let Some(days) =
        openproxy_db::app_config::load_usage_daily_rollup_retention_days_from_db(w)?
    {
        config.storage.maintenance.usage_daily_rollup_retention_days = days;
    }
    tracing::info!(
        usage_retention_days = config.storage.maintenance.usage_retention_days,
        usage_daily_rollup_retention_days =
            config.storage.maintenance.usage_daily_rollup_retention_days,
        "loaded usage retention settings from app_config"
    );
    Ok(())
}

/// Hydrate the live-tunable concurrency caps. Absent rows keep the compiled
/// defaults (10 per key / 512 global).
fn load_persisted_concurrency_caps(
    w: &WriterGuard<'_>,
    max_concurrent_per_key: &mut usize,
    max_concurrent_global: &mut usize,
) -> anyhow::Result<()> {
    if let Some(v) = openproxy_db::app_config::load_max_concurrent_per_key_from_db(w)? {
        *max_concurrent_per_key = v;
    }
    if let Some(v) = openproxy_db::app_config::load_max_concurrent_global_from_db(w)? {
        *max_concurrent_global = v;
    }
    tracing::info!(
        max_concurrent_per_key = *max_concurrent_per_key,
        max_concurrent_global = *max_concurrent_global,
        "loaded concurrency caps from app_config (defaults 10 per key / 512 global)"
    );
    Ok(())
}

fn run_provider_and_combo_seeding(w: &WriterGuard<'_>) -> anyhow::Result<()> {
    let seeded = openproxy_core::seed::seed_builtin_providers(w)?;
    if seeded > 0 {
        tracing::info!(seeded, "auto-seeded built-in providers on first start");
    }

    if openproxy_core::seed::seed_virtual_combo_provider(w)? {
        tracing::info!("auto-seeded virtual 'combo' provider for sub-combo targets");
    }
    Ok(())
}

fn run_model_and_usage_backfills(w: &WriterGuard<'_>) -> anyhow::Result<usize> {
    let mut total = 0usize;
    let backfilled: usize = openproxy_core::seed::backfill_model_metadata(w)? as usize;
    if backfilled > 0 {
        tracing::info!(
            backfilled,
            "backfilled model metadata from heuristics on first start"
        );
        total += backfilled;
    }

    let normalized = openproxy_core::models_dev_sync::backfill_model_id_normalized(w)?;
    if normalized > 0 {
        tracing::info!(
            normalized,
            "backfilled model_id_normalized for existing model rows on boot"
        );
        total += normalized;
    }

    // Retry the shared historical recalculation if competing writers hold SQLite.
    let cost_backfilled = openproxy_db::with_busy_retry("backfill::backfill_usage_pricing", || {
        openproxy_db::cost::backfill_usage_pricing(w)
    })
    .unwrap_or_else(|e| {
        tracing::warn!(error = %e, "backfill_usage_pricing failed in background pass");
        0
    });
    if cost_backfilled > 0 {
        tracing::info!(
            cost_backfilled,
            "backfilled cost_usd on historical usage rows from updated pricing"
        );
        total += cost_backfilled;
    }

    Ok(total)
}

fn ensure_bootstrap_key_logged(w: &WriterGuard<'_>) -> anyhow::Result<()> {
    if let Some(b) = openproxy_core::bootstrap::ensure_bootstrap_key(w, "bootstrap")? {
        tracing::info!(
            id = b.id.0,
            prefix = ?b.key_prefix,
            "bootstrap key ready (plaintext written to the 0600 drop file named in the WARN log above)"
        );
    }
    Ok(())
}

/// Full boot-time backfill: provider seed, model-metadata backfill, usage
/// repricing, bootstrap key creation. Meant to be called from
/// [`crate::background::BackfillService`] so the listener socket binds before the
/// slow operations finish.
///
/// Returns the total rows touched across all steps; the caller uses it to update
/// the admin UI's "warming up" banner.
pub(crate) fn run_boot_backfill(w: &WriterGuard<'_>) -> anyhow::Result<usize> {
    run_provider_and_combo_seeding(w)?;
    let total = run_model_and_usage_backfills(w)?;
    ensure_bootstrap_key_logged(w)?;
    Ok(total)
}

/// Periodic post-boot backfill: skips provider seeding and bootstrap-key
/// checks, running only historical usage pricing backfill.
pub(crate) fn run_periodic_usage_backfill(w: &WriterGuard<'_>) -> usize {
    let cost_backfilled = openproxy_db::with_busy_retry("backfill::backfill_usage_pricing", || {
        openproxy_db::cost::backfill_usage_pricing(w)
    })
    .unwrap_or_else(|e| {
        tracing::warn!(error = %e, "backfill_usage_pricing failed in periodic pass");
        0
    });
    if cost_backfilled > 0 {
        tracing::info!(
            cost_backfilled,
            "backfilled cost_usd on historical usage rows from updated pricing"
        );
    }
    cost_backfilled
}
