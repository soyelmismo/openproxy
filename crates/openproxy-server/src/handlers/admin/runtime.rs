use super::{
    ApiError, AppState, CircuitBreakerConfig, CoreError, RacingConfig, RetriesConfig, Serialize,
    TimeoutsConfig, core_db,
};
use axum::{Json, extract::State};
use openproxy_types::config::TargetErrorMaskingConfig;

/// Read-only view of the relevant `AppConfig` sections.
#[derive(Debug, Clone, Serialize)]
pub struct RuntimeConfigResponse {
    pub timeouts: TimeoutsConfig,
    pub retries: RetriesConfig,
    pub circuit_breaker: CircuitBreakerConfig,
    pub racing: RacingConfig,
    /// Lifetime in seconds for recorded request/response bodies and headers.
    /// `0` prunes bodies on the next tick.
    pub recording_ttl_secs: i64,
    pub compression: openproxy_compression::CompressionMode,
    /// When true, idle_chunk timeouts are retryable (pipeline falls through to
    /// the next target).
    pub idle_chunk_retryable: bool,
    pub quota_protection: openproxy_types::config::QuotaProtectionConfig,
    pub pii: openproxy_types::config::PiiConfig,
    /// Input-modality routing (image requests restricted to vision targets).
    pub modality_routing: openproxy_types::config::ModalityRoutingConfig,
    /// Upstream target failures masked for combo callers.
    pub error_masking: TargetErrorMaskingConfig,
    pub pii_enabled: bool,
    pub pii_reversible: bool,
    pub pii_redact_logs: bool,
    pub pii_entities: Vec<openproxy_types::config::PiiEntity>,
    /// When false, notification inserts and broadcasts are globally suppressed.
    /// Default true.
    pub notifications_enabled: bool,
    /// Per-key concurrent-request cap (fairness bound).
    pub max_concurrent_per_key: usize,
    /// Proxy-wide concurrent-request cap (memory/socket guard).
    pub max_concurrent_global: usize,
    /// Live count of requests in flight across every key.
    pub in_flight: usize,
}

pub fn router() -> axum::Router<AppState> {
    axum::Router::new()
        .route("/", axum::routing::get(get_runtime_config))
        .route("/version", axum::routing::get(admin_version))
        .route("/timeouts", axum::routing::put(put_runtime_timeouts))
        .route(
            "/recording-ttl",
            axum::routing::get(get_recording_ttl).put(put_recording_ttl),
        )
        .route("/compression", axum::routing::put(put_runtime_compression))
        .route(
            "/idle-chunk-retryable",
            axum::routing::put(put_idle_chunk_retryable),
        )
        .route(
            "/quota-protection",
            axum::routing::put(put_runtime_quota_protection),
        )
        .route(
            "/pii",
            axum::routing::get(get_runtime_pii).put(put_runtime_pii),
        )
        .route(
            "/modality-routing",
            axum::routing::get(get_runtime_modality_routing).put(put_runtime_modality_routing),
        )
        .route(
            "/error-masking",
            axum::routing::get(get_runtime_error_masking).put(put_runtime_error_masking),
        )
        .route(
            "/maintenance",
            axum::routing::get(get_maintenance_config).put(put_maintenance_config),
        )
        .route(
            "/notifications-enabled",
            axum::routing::put(put_notifications_enabled),
        )
        .route(
            "/concurrency",
            axum::routing::get(get_concurrency_caps).put(put_concurrency_caps),
        )
        .route("/vacuum-status", axum::routing::get(get_vacuum_status))
        .route("/backfill-status", axum::routing::get(get_backfill_status))
        .route(
            "/usage-worker-status",
            axum::routing::get(get_usage_worker_status),
        )
}

pub async fn get_usage_worker_status(
    State(state): State<AppState>,
) -> Result<Json<openproxy_pipeline::worker::WorkerStats>, ApiError> {
    Ok(Json(state.usage_worker_stats().await?))
}

/// `GET /admin/health` — public liveness probe for load balancers.
///
/// Security (OP-26): status only, no version. The exact binary version is
/// available at the authenticated `GET /admin/api/version`.
pub async fn admin_health() -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "status": "ok",
    }))
}

/// `GET /admin/api/version` — authenticated binary version (OP-26).
pub async fn admin_version() -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

pub async fn get_runtime_config(
    State(s): State<AppState>,
) -> Result<Json<RuntimeConfigResponse>, ApiError> {
    let cfg = s.config();
    let pii = s.pii_config();
    Ok(Json(RuntimeConfigResponse {
        timeouts: s.timeouts(),
        retries: cfg.retries,
        circuit_breaker: cfg.circuit_breaker,
        racing: cfg.racing.clone(),
        recording_ttl_secs: s.recording_ttl_secs(),
        compression: s.compression_mode(),
        idle_chunk_retryable: s.idle_chunk_retryable(),
        quota_protection: s.quota_protection(),
        pii_enabled: pii.pii_enabled,
        pii_reversible: pii.pii_reversible,
        pii_redact_logs: pii.pii_redact_logs,
        pii_entities: pii.pii_entities.clone(),
        pii,
        modality_routing: s.modality_routing(),
        error_masking: s.error_masking(),
        notifications_enabled: s.notifications_enabled(),
        max_concurrent_per_key: s.max_concurrent_per_key(),
        max_concurrent_global: s.max_concurrent_global(),
        in_flight: s.global_in_flight(),
    }))
}

macro_rules! runtime_config_put {
    (
        $fn_name:ident($body:ident: $body_ty:ty) {
            save: $save_fn:path,
            state: $set_fn:ident,
            $(log: $log_expr:expr,)?
            response: $resp:expr $(,)?
        }
    ) => {
        pub async fn $fn_name(
            State(s): State<AppState>,
            Json($body): Json<$body_ty>,
        ) -> Result<Json<serde_json::Value>, ApiError> {
            crate::error::run_blocking(move || {
            {
                let w = s.db_pool().writer();
                let now = chrono::Utc::now().timestamp();
                $save_fn(&w, &$body, now)?;
            }
            $($log_expr;)?
            let resp = $resp;
            s.$set_fn($body);
            Ok(Json(resp))
            }).await
        }
    };
    (
        $fn_name:ident(Json($body:ident)) -> $val:ident {
            extract: $extract:expr,
            save: $save_fn:path,
            state: $set_fn:ident,
            $(log: $log_expr:expr,)?
            response: $resp:expr $(,)?
        }
    ) => {
        pub async fn $fn_name(
            State(s): State<AppState>,
            Json($body): Json<serde_json::Value>,
        ) -> Result<Json<serde_json::Value>, ApiError> {
            crate::error::run_blocking(move || {
            let $val = $extract;
            {
                let w = s.db_pool().writer();
                let now = chrono::Utc::now().timestamp();
                $save_fn(&w, $val, now)?;
            }
            $($log_expr;)?
            let resp = $resp;
            s.$set_fn($val);
            Ok(Json(resp))
            }).await
        }
    };
}

runtime_config_put!(
    put_runtime_timeouts(body: TimeoutsConfig) {
        save: core_db::app_config::save_timeouts_to_db,
        state: set_timeouts,
        response: serde_json::json!({
            "connect_ms": body.connect_ms,
            "request_send_ms": body.request_send_ms,
            "ttft_ms": body.ttft_ms,
            "idle_chunk_ms": body.idle_chunk_ms,
            "total_ms": body.total_ms,
            "applies_to": "next_requests",
        }),
    }
);

runtime_config_put!(
    put_runtime_compression(body: openproxy_compression::CompressionMode) {
        save: core_db::app_config::save_compression_to_db,
        state: set_compression_mode,
        response: serde_json::json!({
            "mode": body,
            "applies_to": "next_requests",
        }),
    }
);

runtime_config_put!(
    put_idle_chunk_retryable(Json(body)) -> val {
        extract: body
            .get("idle_chunk_retryable")
            .and_then(serde_json::Value::as_bool)
            .ok_or_else(|| {
                ApiError(CoreError::Validation(
                    "idle_chunk_retryable must be a boolean".into(),
                ))
            })?,
        save: core_db::app_config::save_idle_chunk_retryable_to_db,
        state: set_idle_chunk_retryable,
        log: tracing::info!(
            idle_chunk_retryable = val,
            "updated idle_chunk_retryable via admin API"
        ),
        response: serde_json::json!({
            "idle_chunk_retryable": val,
            "applies_to": "next_requests",
        }),
    }
);

runtime_config_put!(
    put_runtime_quota_protection(body: openproxy_types::config::QuotaProtectionConfig) {
        save: core_db::app_config::save_quota_protection_to_db,
        state: set_quota_protection,
        log: tracing::info!(
            enabled = body.enabled,
            threshold_percentage = body.threshold_percentage,
            "updated quota_protection via admin API"
        ),
        response: serde_json::json!({
            "enabled": body.enabled,
            "threshold_percentage": body.threshold_percentage,
            "applies_to": "next_requests",
        }),
    }
);

pub async fn get_runtime_pii(
    State(s): State<AppState>,
) -> Result<Json<openproxy_types::config::PiiConfig>, ApiError> {
    Ok(Json(s.pii_config()))
}

runtime_config_put!(
    put_runtime_pii(body: openproxy_types::config::PiiConfig) {
        save: core_db::app_config::save_pii_config_to_db,
        state: set_pii_config,
        log: tracing::info!(
            pii_enabled = body.pii_enabled,
            pii_reversible = body.pii_reversible,
            pii_redact_logs = body.pii_redact_logs,
            "updated pii config via admin API"
        ),
        response: serde_json::to_value(&body).unwrap_or_default(),
    }
);

pub async fn get_runtime_modality_routing(
    State(s): State<AppState>,
) -> Result<Json<openproxy_types::config::ModalityRoutingConfig>, ApiError> {
    Ok(Json(s.modality_routing()))
}

runtime_config_put!(
    put_runtime_modality_routing(body: openproxy_types::config::ModalityRoutingConfig) {
        save: core_db::app_config::save_modality_routing_to_db,
        state: set_modality_routing,
        log: tracing::info!(
            enabled = body.enabled,
            fallback_to_text_only = body.fallback_to_text_only,
            "updated modality_routing via admin API"
        ),
        response: serde_json::to_value(body).unwrap_or_default(),
    }
);

pub async fn get_runtime_error_masking(
    State(s): State<AppState>,
) -> Result<Json<TargetErrorMaskingConfig>, ApiError> {
    Ok(Json(s.error_masking()))
}

runtime_config_put!(
    put_runtime_error_masking(body: TargetErrorMaskingConfig) {
        save: core_db::app_config::save_error_masking_to_db,
        state: set_error_masking,
        log: tracing::info!(
            enabled = body.enabled,
            "updated error_masking via admin API"
        ),
        response: serde_json::json!({
            "enabled": body.enabled,
            "applies_to": "next_request",
        }),
    }
);

pub async fn get_maintenance_config(
    State(s): State<AppState>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let cfg = s.maintenance_config();
    let status = s.vacuum_status();
    Ok(Json(serde_json::json!({
        "auto_vacuum": cfg.auto_vacuum,
        "vacuum_interval_hours": cfg.interval_secs / 3600,
        "usage_retention_days": cfg.usage_retention_days,
        "usage_daily_rollup_retention_days": cfg.usage_daily_rollup_retention_days,
        "vacuum_status": status,
    })))
}

pub async fn put_maintenance_config(
    State(s): State<AppState>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let mut cfg = s.maintenance_config();
    if let Some(v) = body.get("auto_vacuum").and_then(serde_json::Value::as_bool) {
        cfg.auto_vacuum = v;
    }
    if let Some(v) = body
        .get("vacuum_interval_hours")
        .and_then(serde_json::Value::as_u64)
    {
        cfg.interval_secs = v.max(1) * 3600;
    }
    let updated_usage_retention = body
        .get("usage_retention_days")
        .and_then(serde_json::Value::as_u64)
        .map(|v| u32::try_from(v).unwrap_or(u32::MAX));
    if let Some(v) = updated_usage_retention {
        cfg.usage_retention_days = v;
    }
    let updated_daily_rollup_retention = body
        .get("usage_daily_rollup_retention_days")
        .and_then(serde_json::Value::as_u64)
        .map(|v| u32::try_from(v).unwrap_or(u32::MAX));
    if let Some(v) = updated_daily_rollup_retention {
        cfg.usage_daily_rollup_retention_days = v;
    }

    if updated_usage_retention.is_some() || updated_daily_rollup_retention.is_some() {
        let pool = std::sync::Arc::clone(s.db_pool());
        tokio::task::spawn_blocking(move || -> Result<(), CoreError> {
            let w = pool.writer();
            let now = chrono::Utc::now().timestamp();
            if let Some(days) = updated_usage_retention {
                core_db::app_config::save_usage_retention_days_to_db(&w, days, now)?;
            }
            if let Some(days) = updated_daily_rollup_retention {
                core_db::app_config::save_usage_daily_rollup_retention_days_to_db(&w, days, now)?;
            }
            Ok(())
        })
        .await
        .map_err(|e| ApiError(CoreError::Internal(format!("persist maintenance task failed: {e}"))))??;
    }

    let auto_vacuum = cfg.auto_vacuum;
    let vacuum_interval_hours = cfg.interval_secs / 3600;
    let usage_retention_days = cfg.usage_retention_days;
    let usage_daily_rollup_retention_days = cfg.usage_daily_rollup_retention_days;
    s.set_maintenance_config(cfg);
    Ok(Json(serde_json::json!({
        "updated": true,
        "config": {
            "auto_vacuum": auto_vacuum,
            "vacuum_interval_hours": vacuum_interval_hours,
            "usage_retention_days": usage_retention_days,
            "usage_daily_rollup_retention_days": usage_daily_rollup_retention_days,
        }
    })))
}

pub async fn get_vacuum_status(
    State(s): State<AppState>,
) -> Result<Json<crate::state::VacuumStatus>, ApiError> {
    Ok(Json(s.vacuum_status()))
}

/// Snapshot of the boot-time backfill status. The dashboard polls this to render a
/// "warming up" / "backfilling" banner while the `backfill_usage_pricing`
/// full-table scan runs on the `BackfillService` worker instead of blocking the
/// listener socket at boot.
pub async fn get_backfill_status(
    State(s): State<AppState>,
) -> Result<Json<crate::state::BackfillStatus>, ApiError> {
    Ok(Json(s.backfill_status()))
}

pub async fn get_recording_ttl(
    State(s): State<AppState>,
) -> Result<Json<serde_json::Value>, ApiError> {
    Ok(Json(serde_json::json!({
        "recording_ttl_secs": s.recording_ttl_secs(),
    })))
}

runtime_config_put!(
    put_recording_ttl(Json(body)) -> ttl_secs {
        extract: {
            let ttl = body
                .get("recording_ttl_secs")
                .and_then(serde_json::Value::as_i64)
                .ok_or_else(|| CoreError::Validation("missing 'recording_ttl_secs' integer".into()))?;
            if ttl < 0 {
                return Err(
                    CoreError::Validation("'recording_ttl_secs' must be non-negative".into()).into(),
                );
            }
            ttl
        },
        save: core_db::app_config::save_recording_ttl_to_db,
        state: set_recording_ttl_secs,
        response: serde_json::json!({
            "recording_ttl_secs": ttl_secs,
            "applies_to": "next_prune_tick",
        }),
    }
);

// PUT /admin/api/config/notifications-enabled
//
// Global notifications master switch. When disabled, notification inserts and
// broadcasts are suppressed everywhere; re-enabling resumes generation. Persisted
// under the `notifications_enabled` key in `app_config`; the live flag flips
// immediately so subsequent requests are gated without a restart.
runtime_config_put!(
    put_notifications_enabled(Json(body)) -> enabled {
        extract: body
            .get("notifications_enabled")
            .and_then(serde_json::Value::as_bool)
            .ok_or_else(|| {
                ApiError(CoreError::Validation(
                    "notifications_enabled must be a boolean".into(),
                ))
            })?,
        save: core_db::app_config::save_notifications_enabled_to_db,
        state: set_notifications_enabled,
        log: tracing::info!(
            enabled = enabled,
            "updated notifications_enabled via admin API"
        ),
        response: serde_json::json!({
            "notifications_enabled": enabled,
            "applies_to": "next_notification_event",
        }),
    }
);

/// `GET /admin/api/config/concurrency` — live concurrency caps + occupancy.
pub async fn get_concurrency_caps(
    State(s): State<AppState>,
) -> Result<Json<serde_json::Value>, ApiError> {
    Ok(Json(serde_json::json!({
        "max_concurrent_per_key": s.max_concurrent_per_key(),
        "max_concurrent_global": s.max_concurrent_global(),
        "in_flight": s.global_in_flight(),
    })))
}

/// `PUT /admin/api/config/concurrency`
///
/// Retunes the two concurrency ceilings without a restart. Both are guards
/// against resource exhaustion, not quotas: the per-key cap keeps one client
/// from monopolising the pool, the global cap bounds total memory/sockets.
/// In-flight requests keep their slot; the new caps apply to the next acquire.
pub async fn put_concurrency_caps(
    State(s): State<AppState>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let per_key = body
        .get("max_concurrent_per_key")
        .and_then(serde_json::Value::as_u64);
    let global = body
        .get("max_concurrent_global")
        .and_then(serde_json::Value::as_u64);
    if per_key.is_none() && global.is_none() {
        return Err(ApiError(CoreError::Validation(
            "provide 'max_concurrent_per_key' and/or 'max_concurrent_global'".into(),
        )));
    }
    let per_key = per_key.map_or(s.max_concurrent_per_key(), |v| v as usize);
    let global = global.map_or(s.max_concurrent_global(), |v| v as usize);
    if per_key == 0 || global == 0 {
        return Err(ApiError(CoreError::Validation(
            "concurrency caps must be at least 1".into(),
        )));
    }
    if per_key > global {
        return Err(ApiError(CoreError::Validation(format!(
            "'max_concurrent_per_key' ({per_key}) cannot exceed 'max_concurrent_global' ({global})"
        ))));
    }
    crate::error::run_blocking(move || {
        {
            let w = s.db_pool().writer();
            let now = chrono::Utc::now().timestamp();
            core_db::app_config::save_max_concurrent_per_key_to_db(&w, per_key, now)?;
            core_db::app_config::save_max_concurrent_global_to_db(&w, global, now)?;
        }
        tracing::info!(
            max_concurrent_per_key = per_key,
            max_concurrent_global = global,
            "updated concurrency caps via admin API"
        );
        s.set_max_concurrent_per_key(per_key);
        s.set_max_concurrent_global(global);
        Ok(Json(serde_json::json!({
            "max_concurrent_per_key": per_key,
            "max_concurrent_global": global,
            "in_flight": s.global_in_flight(),
            "applies_to": "next_request",
        })))
    })
    .await
}

#[cfg(test)]
#[path = "../../../tests/unit/handlers__admin__runtime.rs"]
mod tests;
