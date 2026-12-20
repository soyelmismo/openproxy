use super::{
    ADMIN_LOCK_TIMEOUT, AccountId, ApiError, ApiKeyId, AppState, ComboId, CoreError, Deserialize,
    ProviderId, Serialize, UsageFilter, analytics,
};
use axum::{
    Json,
    extract::{Query, State},
};

use openproxy_core::usage as core_usage;

pub use super::usage_ws::{
    ClientWsMessage, NotifRxEvent, USAGE_RECENT_MAX_SINCE_ID, UsageStreamQuery, WS_OUTBOX_CAPACITY,
    stream_usage_rows, usage_stream,
};

pub const ERRORS_DEFAULT_LIMIT: u32 = 100;
pub const USAGE_RECENT_DEFAULT_LIMIT: u32 = 50;
pub const USAGE_RECENT_MAX_LIMIT: u32 = 500;

#[derive(Debug, Default, Deserialize)]
pub struct RecentQuery {
    pub since_id: Option<i64>,
    pub limit: Option<u32>,
}

#[derive(Debug, Default, Deserialize)]
pub struct DetailQuery {
    pub id: Option<i64>,
    pub trace_id: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct UsageDetailResponse {
    pub row: core_usage::UsageDetailRow,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct UsageQuery {
    pub from: Option<String>,
    pub to: Option<String>,
    pub provider_id: Option<String>,
    pub model_id: Option<String>,
    pub account_id: Option<i64>,
    pub combo_id: Option<i64>,
    pub api_key_id: Option<i64>,
    /// Ownership filter: `personal`, `customer`, or absent for all keys.
    pub api_key_kind: Option<String>,
    pub preset: Option<String>,
    /// Comma-separated upstream models excluded from every aggregate
    /// (the analytics ranking view toggles these per entry).
    pub exclude_models: Option<String>,
    /// Comma-separated providers excluded from every aggregate.
    pub exclude_providers: Option<String>,
    /// Optional bucket granularity for `/usage/dashboard` (`hour` | `day`).
    #[serde(default)]
    pub granularity: Option<String>,
    /// Optional row cap for recent errors in `/usage/dashboard`.
    #[serde(default)]
    pub limit: Option<u32>,
    /// Set by the tenant/public-scope guard, not by the query string.
    #[serde(skip)]
    pub public_scope: Option<core_usage::analytics::filter::PublicScope>,
}

/// Comma-separated query value -> trimmed, deduped, non-empty list.
/// Hard cap keeps pathological queries from bloating the SQL placeholders.
fn parse_exclude_list(raw: Option<&str>) -> Vec<String> {
    const MAX_EXCLUSIONS: usize = 100;
    let mut seen = std::collections::HashSet::new();
    raw.into_iter()
        .flat_map(|s| s.split(','))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .take(MAX_EXCLUSIONS)
        .filter(|s| seen.insert((*s).to_owned()))
        .map(str::to_owned)
        .collect()
}

pub fn router() -> axum::Router<AppState> {
    let router = axum::Router::new()
        .route("/dashboard", axum::routing::get(usage_dashboard))
        .route("/summary", axum::routing::get(usage_summary));
    // The plan-quota view only exists with payments (api_key_quotas).
    #[cfg(feature = "payments")]
    let router = router.route("/quota", axum::routing::get(usage_quota));
    router
        .route("/by-model", axum::routing::get(usage_by_model))
        .route("/by-provider", axum::routing::get(usage_by_provider))
        .route("/by-combo", axum::routing::get(usage_by_combo))
        .route(
            "/monthly-by-provider",
            axum::routing::get(usage_monthly_by_provider),
        )
        .route("/by-day", axum::routing::get(usage_by_day))
        .route("/by-hour", axum::routing::get(usage_by_hour))
        .route("/by-account", axum::routing::get(usage_by_account))
        .route("/by-status", axum::routing::get(usage_by_status))
        .route("/errors", axum::routing::get(usage_errors))
        .route("/latency", axum::routing::get(usage_latency))
        .route("/races", axum::routing::get(usage_races))
        .route("/recent", axum::routing::get(usage_recent))
        .route("/detail", axum::routing::get(usage_detail))
        .route(
            "/recompute-costs",
            axum::routing::post(recompute_usage_costs),
        )
}

/// GET /admin/api/usage/quota — the caller's own dollar-quota status.
/// Served to `analytics`-scoped keys (the guard above allows GET /usage/*),
/// so a customer can see their 5h / weekly consumption, the plan balance and
/// the plan expiry.
#[cfg(feature = "payments")]
pub async fn usage_quota(
    State(s): State<AppState>,
    identity: Option<axum::Extension<super::auth::AdminIdentity>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let Some(key_id) = identity.as_ref().and_then(|ext| ext.0.key_id()) else {
        // Dev bypass / master key: no per-key quota concept.
        return Ok(Json(serde_json::json!({ "enabled": false })));
    };
    let status = s
        .db_pool()
        .spawn_read(move |r| openproxy_core::api_key_quotas::status(r, ApiKeyId(key_id)))
        .await?;
    Ok(Json(serde_json::to_value(status).map_err(|e| {
        ApiError(CoreError::Internal(format!("quota status: {e}")))
    })?))
}

macro_rules! analytics_handler {
    ($fn_name:ident, $tag:literal, $core_fn:path, $res_ty:ty) => {
        pub async fn $fn_name(
            State(s): State<AppState>,
            identity: Option<axum::Extension<super::auth::AdminIdentity>>,
            Query(mut q): Query<UsageQuery>,
        ) -> Result<axum::response::Response, ApiError> {
            // Security: Enforce tenant isolation for API keys without full "manage" scope.
            // If the key has only "analytics" scope, its queries are strictly scoped to its own key id
            // and projected onto the public space (combo aliases / whitelisted catalog entries).
            if let Some(axum::Extension(ref id)) = identity {
                apply_tenant_and_public_scope(id, &mut q)?;
            }

            let key = format!("analytics:{}:{q:?}", $tag);
            s.read_flights()
                .json(key, move || {
                    let f = q.into_filter()?;
                    let result = run_analytics_query_with_filter(&s, &f, $tag, |conn, fl| {
                        $core_fn(conn, fl)
                    })?;
                    Ok(Json(result))
                })
                .await
        }
    };
}

/// Tenant isolation + public-scope sandbox for non-manage keys.
/// - `api_key_id` is forced to the calling key (own data only).
/// - Ranking exclusions move to the public space: they exclude combo aliases
///   and whitelisted catalog entries, never upstream internals.
/// - The projection the query sees is `{combo alias, whitelisted catalog}`;
///   upstream model ids and internal providers never leave the server.
fn apply_tenant_and_public_scope(
    id: &super::auth::AdminIdentity,
    q: &mut UsageQuery,
) -> Result<(), ApiError> {
    if id.has_manage_scope() {
        return Ok(());
    }
    let own_key_id = id
        .key_id()
        .ok_or_else(|| ApiError(CoreError::Auth("unauthenticated key".into())))?;
    q.api_key_id = Some(own_key_id);

    let mut excluded = parse_exclude_list(q.exclude_models.as_deref());
    excluded.extend(parse_exclude_list(q.exclude_providers.as_deref()));
    excluded.sort();
    excluded.dedup();
    q.exclude_models = None;
    q.exclude_providers = None;

    let (allowed_providers, allowed_models) = match &id.key {
        Some(k) => (k.allowed_providers.clone(), k.allowed_models.clone()),
        None => (None, None),
    };
    q.public_scope = Some(core_usage::analytics::filter::PublicScope {
        excluded_public: excluded,
        allowed_providers,
        allowed_models,
    });
    Ok(())
}

/// GET /admin/api/usage/summary — KPI totals.
///
/// The operator gets the whole row: attempts, winners/losers, latency
/// averages, compression savings. A customer key gets the four numbers its
/// own dashboard shows (requests, tokens, cached tokens, spend). The rest is
/// operator telemetry, and it is never serialised for a customer: the payload
/// simply does not carry those fields.
pub async fn usage_summary(
    State(s): State<AppState>,
    identity: Option<axum::Extension<super::auth::AdminIdentity>>,
    Query(mut q): Query<UsageQuery>,
) -> Result<axum::response::Response, ApiError> {
    // No identity = dev bypass or the master key: full payload.
    let operator = identity
        .as_ref()
        .is_none_or(|axum::Extension(id)| id.has_manage_scope());
    if let Some(axum::Extension(ref id)) = identity {
        apply_tenant_and_public_scope(id, &mut q)?;
    }

    let key = format!("analytics:summary:{operator}:{q:?}");
    s.read_flights()
        .json(key, move || {
            let f = q.into_filter()?;
            let summary: core_usage::UsageSummary =
                run_analytics_query_with_filter(&s, &f, "summary", |conn, fl| {
                    core_usage::summary(conn, fl)
                })?;
            let value = if operator {
                serde_json::to_value(summary)
            } else {
                Ok(serde_json::json!({
                    "unique_requests": summary.unique_requests,
                    "total_prompt_tokens": summary.total_prompt_tokens,
                    "total_completion_tokens": summary.total_completion_tokens,
                    "total_cached_tokens": summary.total_cached_tokens,
                    "total_cost_usd": summary.total_cost_usd,
                }))
            }
            .map_err(|e| ApiError(CoreError::Internal(format!("summary serialize: {e}"))))?;
            Ok(Json(value))
        })
        .await
}

/// Consolidated analytics payload: fetches all dashboard widgets on a single
/// DB reader acquisition instead of firing 10 concurrent `/usage/*` requests
/// that contend on the reader pool and trigger `reader lock busy`.
const ANALYTICS_DASHBOARD_LOCK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

#[derive(Serialize)]
struct UsageDashboardResponse {
    summary: serde_json::Value,
    by_model: Vec<core_usage::ByModelRow>,
    by_provider: Vec<core_usage::ByProviderRow>,
    monthly_by_provider: Vec<core_usage::MonthlyByProviderRow>,
    latency: Option<analytics::LatencyPercentiles>,
    races: Option<analytics::RaceStats>,
    by_day: Vec<core_usage::ByDayRow>,
    by_status: Vec<core_usage::ByStatusRow>,
    by_combo: Vec<core_usage::ByComboRow>,
    errors: Vec<core_usage::ErrorRow>,
}

pub async fn usage_dashboard(
    State(s): State<AppState>,
    identity: Option<axum::Extension<super::auth::AdminIdentity>>,
    Query(mut q): Query<UsageQuery>,
) -> Result<axum::response::Response, ApiError> {
    let operator = identity
        .as_ref()
        .is_none_or(|axum::Extension(id)| id.has_manage_scope());
    if let Some(axum::Extension(ref id)) = identity {
        apply_tenant_and_public_scope(id, &mut q)?;
    }

    let hourly = match q.granularity.as_deref() {
        Some("hour") => true,
        Some("day") => false,
        _ => matches!(q.preset.as_deref(), Some("today" | "7d")),
    };
    let error_limit = q
        .limit
        .map(|l| l.clamp(1, 200))
        .unwrap_or(ERRORS_DEFAULT_LIMIT);

    let key = format!("analytics:dashboard:{operator}:{hourly}:{error_limit}:{q:?}");
    s.read_flights()
        .json(key, move || {
            let f = q.into_filter()?;
            let reader = s
                .db_pool()
                .try_reader_for(ANALYTICS_DASHBOARD_LOCK_TIMEOUT)
                .ok_or_else(|| {
                    ApiError(CoreError::ServiceUnavailable(
                        "reader lock busy: another query is holding the database; retry in a few seconds"
                            .into(),
                    ))
                })?;

            let run_all = |conn: &openproxy_db::conn::ReaderGuard<'_>| -> Result<UsageDashboardResponse, CoreError> {
                let summary_raw = core_usage::summary(conn, &f)?;
                let summary = if operator {
                    serde_json::to_value(summary_raw)
                } else {
                    Ok(serde_json::json!({
                        "unique_requests": summary_raw.unique_requests,
                        "total_prompt_tokens": summary_raw.total_prompt_tokens,
                        "total_completion_tokens": summary_raw.total_completion_tokens,
                        "total_cached_tokens": summary_raw.total_cached_tokens,
                        "total_cost_usd": summary_raw.total_cost_usd,
                    }))
                }
                .map_err(|e| CoreError::Internal(format!("summary serialize: {e}")))?;

                let by_model = core_usage::by_model(conn, &f)?;
                let by_day = if hourly {
                    core_usage::by_hour(conn, &f)?
                } else {
                    core_usage::by_day(conn, &f)?
                };

                if !operator {
                    return Ok(UsageDashboardResponse {
                        summary,
                        by_model,
                        by_provider: Vec::new(),
                        monthly_by_provider: Vec::new(),
                        latency: None,
                        races: None,
                        by_day,
                        by_status: Vec::new(),
                        by_combo: Vec::new(),
                        errors: Vec::new(),
                    });
                }

                Ok(UsageDashboardResponse {
                    summary,
                    by_model,
                    by_provider: core_usage::by_provider(conn, &f)?,
                    monthly_by_provider: core_usage::monthly_by_provider(conn, &f)?,
                    latency: Some(analytics::latency_percentiles(conn, &f)?),
                    races: Some(analytics::race_stats(conn, &f)?),
                    by_day,
                    by_status: core_usage::by_status(conn, &f)?,
                    by_combo: core_usage::by_combo(conn, &f)?,
                    errors: core_usage::errors(conn, &f, error_limit)?,
                })
            };

            let resp = match run_all(&reader) {
                Ok(r) => r,
                Err(err) if is_disk_io_error(&err) => {
                    tracing::warn!(
                        error = %err,
                        query = "dashboard",
                        "analytics query failed with disk I/O error; attempting WAL checkpoint + retry"
                    );
                    drop(reader);
                    let reader2 = recover_and_retry_reader(&s, "dashboard")?;
                    run_all(&reader2).map_err(ApiError)?
                }
                Err(err) => return Err(ApiError(err)),
            };
            Ok(Json(resp))
        })
        .await
}

analytics_handler!(
    usage_by_model,
    "by_model",
    core_usage::by_model,
    Vec<core_usage::ByModelRow>
);
analytics_handler!(
    usage_by_provider,
    "by_provider",
    core_usage::by_provider,
    Vec<core_usage::ByProviderRow>
);
analytics_handler!(
    usage_monthly_by_provider,
    "monthly_by_provider",
    core_usage::monthly_by_provider,
    Vec<core_usage::MonthlyByProviderRow>
);
analytics_handler!(
    usage_by_day,
    "by_day",
    core_usage::by_day,
    Vec<core_usage::ByDayRow>
);
analytics_handler!(
    usage_by_hour,
    "by_hour",
    core_usage::by_hour,
    Vec<core_usage::ByDayRow>
);
analytics_handler!(
    usage_by_account,
    "by_account",
    core_usage::by_account,
    Vec<core_usage::ByAccountRow>
);
analytics_handler!(
    usage_by_combo,
    "by_combo",
    core_usage::by_combo,
    Vec<core_usage::ByComboRow>
);
analytics_handler!(
    usage_by_status,
    "by_status",
    core_usage::by_status,
    Vec<core_usage::ByStatusRow>
);
analytics_handler!(
    usage_latency,
    "latency",
    analytics::latency_percentiles,
    analytics::LatencyPercentiles
);
analytics_handler!(
    usage_races,
    "races",
    analytics::race_stats,
    analytics::RaceStats
);

pub async fn usage_errors(
    State(s): State<AppState>,
    identity: Option<axum::Extension<super::auth::AdminIdentity>>,
    Query(mut q): Query<UsageQuery>,
) -> Result<Json<Vec<core_usage::ErrorRow>>, ApiError> {
    // Security: Enforce tenant isolation + public projection for API keys
    // without full "manage" scope.
    if let Some(axum::Extension(ref id)) = identity {
        apply_tenant_and_public_scope(id, &mut q)?;
    }

    crate::error::run_bulk_read_blocking(move || {
        let f = q.into_filter()?;
        let result = run_analytics_query_with_filter(&s, &f, "errors", |conn, fl| {
            core_usage::errors(conn, fl, ERRORS_DEFAULT_LIMIT)
        })?;
        Ok(Json(result))
    })
    .await
}

pub async fn recompute_usage_costs(
    State(s): State<AppState>,
    identity: Option<axum::Extension<super::auth::AdminIdentity>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    if let Some(axum::Extension(ref id)) = identity
        && !id.has_manage_scope()
    {
        return Err(ApiError(CoreError::Auth(
            "forbidden: recomputing costs requires manage scope".into(),
        )));
    }
    let updated = s
        .db_pool()
        .spawn_write(|w| openproxy_db::cost::backfill_usage_pricing(w))
        .await?;
    Ok(Json(serde_json::json!({
        "message": format!("re-priced {} usage rows", updated),
        "updated": updated,
    })))
}

pub async fn usage_recent(
    State(s): State<AppState>,
    identity: Option<axum::Extension<super::auth::AdminIdentity>>,
    Query(q): Query<RecentQuery>,
) -> Result<Json<Vec<openproxy_types::usage::RecentUsageRow>>, ApiError> {
    if let Some(axum::Extension(ref id)) = identity
        && !id.has_manage_scope()
    {
        // Analytics-only users are prohibited from watching the global request stream.
        return Err(ApiError(CoreError::Auth(
            "forbidden: global request log stream requires manage scope".into(),
        )));
    }

    crate::error::run_bulk_read_blocking(move || {
        let since_id = q.since_id.unwrap_or(0).clamp(0, USAGE_RECENT_MAX_SINCE_ID);
        let limit = q
            .limit
            .unwrap_or(USAGE_RECENT_DEFAULT_LIMIT)
            .clamp(1, USAGE_RECENT_MAX_LIMIT);
        // Read-only SELECT — use the READER. The dashboard polls this
        // endpoint frequently; going through the writer would
        // serialize every poll against `cost::record` writes.
        let r = s.db_pool().reader();
        // SEC-MEDIUM-C fix: drop the heavy request/response payloads
        // from the WS/REST surface — they can be multi-MB and would
        // fan out PII to every dashboard subscriber. The detail
        // endpoint reads them straight from the database on demand.
        let rows = if since_id == 0 {
            core_usage::recent_desc_light(&r, limit)?
        } else {
            core_usage::recent_light(&r, since_id, limit)?
        };
        let rows: Vec<_> = rows
            .into_iter()
            .map(openproxy_types::usage::redact_for_broadcast)
            .collect();
        Ok(Json(rows))
    })
    .await
}

fn fetch_usage_detail(
    r: &rusqlite::Connection,
    q: &DetailQuery,
) -> Result<Option<core_usage::UsageDetailRow>, ApiError> {
    if let Some(id) = q.id
        && id > 0
    {
        return core_usage::detail_by_id(r, id).map_err(ApiError);
    }
    if let Some(trace_id) = q.trace_id.as_deref() {
        return core_usage::detail_by_trace_id(r, trace_id).map_err(ApiError);
    }
    if let Some(id) = q.id {
        return core_usage::detail_by_id(r, id).map_err(ApiError);
    }
    Err(ApiError(CoreError::Validation(
        "Either 'id' or 'trace_id' query parameter must be provided".into(),
    )))
}

pub async fn usage_detail(
    State(s): State<AppState>,
    identity: Option<axum::Extension<super::auth::AdminIdentity>>,
    Query(q): Query<DetailQuery>,
) -> Result<Json<UsageDetailResponse>, ApiError> {
    let identity = identity
        .ok_or_else(|| ApiError(CoreError::Auth("unauthenticated".into())))?
        .0;
    // Analytics-only keys cannot read row detail at all: the response carries
    // upstream internals (target model/provider of the combo) that the public
    // projection deliberately hides.
    if !identity.has_manage_scope() {
        return Err(ApiError(CoreError::Auth(
            "forbidden: usage detail requires manage scope".into(),
        )));
    }
    crate::error::run_bulk_read_blocking(move || {
        let r = s.db_pool().reader();

        let row = fetch_usage_detail(&r, &q)?;
        let Some(r) = row else {
            return Err(ApiError(CoreError::Internal(format!(
                "usage row not found for query {q:?}"
            ))));
        };

        Ok(Json(UsageDetailResponse { row: r }))
    })
    .await
}

fn is_disk_io_error(err: &CoreError) -> bool {
    let err_str = format!("{err:?}");
    err_str.contains("disk I/O")
        || err_str.contains("SQLITE_IOERR")
        || err_str.contains("database disk image is malformed")
}

fn recover_and_retry_reader<'a>(
    state: &'a AppState,
    query_name: &str,
) -> Result<openproxy_db::conn::ReaderGuard<'a>, ApiError> {
    {
        let w = state.db_pool().writer();
        let _ = w.pragma_update(None, "wal_checkpoint", "TRUNCATE");
    }
    tracing::info!(
        query = %query_name,
        "analytics retry: reopening DB connections to clear stale page cache"
    );
    if let Err(reopen_err) = state.db_pool().reopen() {
        tracing::warn!(
            error = %reopen_err,
            "analytics retry: reopen failed (continuing with existing connection)"
        );
    }
    state
        .db_pool()
        .try_reader_for(ADMIN_LOCK_TIMEOUT)
        .ok_or_else(|| {
            ApiError(CoreError::ServiceUnavailable(
                "reader lock busy on retry; the database may be under heavy load".into(),
            ))
        })
}

pub(crate) fn run_analytics_query_with_filter<T, F>(
    state: &AppState,
    filter: &core_usage::UsageFilter,
    query_name: &str,
    query_fn: F,
) -> Result<T, ApiError>
where
    F: Fn(&openproxy_db::conn::ReaderGuard<'_>, &core_usage::UsageFilter) -> Result<T, CoreError>,
{
    let reader = state
        .db_pool()
        .try_reader_for(ADMIN_LOCK_TIMEOUT)
        .ok_or_else(|| {
            ApiError(CoreError::ServiceUnavailable(
                "reader lock busy: another query is holding the database; retry in a few seconds"
                    .into(),
            ))
        })?;

    match query_fn(&reader, filter) {
        Ok(result) => Ok(result),
        Err(err) => {
            if !is_disk_io_error(&err) {
                return Err(ApiError(err));
            }

            tracing::warn!(
                error = %err,
                query = %query_name,
                "analytics query failed with disk I/O error; attempting WAL checkpoint + retry"
            );

            drop(reader);
            let reader2 = recover_and_retry_reader(state, query_name)?;
            query_fn(&reader2, filter).map_err(ApiError)
        }
    }
}

fn iso_z(dt: chrono::DateTime<chrono::Utc>) -> String {
    dt.format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

fn midnight_iso(y: i32, m: u32, d: u32) -> String {
    use chrono::{NaiveDate, TimeZone, Utc};
    let Some(naive) = NaiveDate::from_ymd_opt(y, m, d).and_then(|dt| dt.and_hms_opt(0, 0, 0))
    else {
        return String::new();
    };
    iso_z(Utc.from_utc_datetime(&naive))
}

fn compute_calendar_preset(
    preset: &str,
    y: i32,
    m: u32,
    today: chrono::NaiveDate,
) -> Option<(String, String)> {
    use chrono::{Datelike, Duration};
    match preset {
        "today" => {
            let from = midnight_iso(y, m, today.day());
            let tomorrow = today + Duration::days(1);
            let to = midnight_iso(tomorrow.year(), tomorrow.month(), tomorrow.day());
            Some((from, to))
        }
        "this_month" => {
            let from = midnight_iso(y, m, 1);
            let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
            let to = midnight_iso(ny, nm, 1);
            Some((from, to))
        }
        "last_month" => {
            let (ly, lm) = if m == 1 { (y - 1, 12) } else { (y, m - 1) };
            let from = midnight_iso(ly, lm, 1);
            let to = midnight_iso(y, m, 1);
            Some((from, to))
        }
        "last_6_months" => {
            let mut ly = y;
            let mut lm = m;
            for _ in 0..6 {
                if lm == 1 {
                    lm = 12;
                    ly -= 1;
                } else {
                    lm -= 1;
                }
            }
            let from = midnight_iso(ly, lm, 1);
            let to = midnight_iso(y, m, 1);
            Some((from, to))
        }
        "ytd" => {
            let from = midnight_iso(y, 1, 1);
            let to = midnight_iso(y + 1, 1, 1);
            Some((from, to))
        }
        _ => None,
    }
}

pub(crate) fn resolve_preset(preset: &str) -> Result<Option<(String, String)>, ApiError> {
    use chrono::{Datelike, Duration, Utc};
    let now = Utc::now();

    if let Some(range) = compute_calendar_preset(preset, now.year(), now.month(), now.date_naive())
    {
        return Ok(Some(range));
    }

    match preset {
        "7d" => Ok(Some((iso_z(now - Duration::days(7)), iso_z(now)))),
        "30d" => Ok(Some((iso_z(now - Duration::days(30)), iso_z(now)))),
        "all_time" | "custom" => Ok(None),
        other => Err(CoreError::Validation(format!(
            "preset must be one of today|7d|30d|this_month|last_month|last_6_months|ytd|all_time|custom; got `{other}`"
        ))
        .into()),
    }
}

fn parse_provider_filter(provider_id: Option<String>) -> Result<Option<ProviderId>, ApiError> {
    provider_id
        .map(|s| {
            if s.is_empty() {
                Err(CoreError::Validation(
                    "provider_id must not be empty".into(),
                ))
            } else {
                Ok(ProviderId::new(s))
            }
        })
        .transpose()
        .map_err(ApiError)
}

pub(crate) fn parse_usage_timestamp(s: &str, field_name: &str) -> Result<String, ApiError> {
    if let Ok(dt) = openproxy_types::timestamp::parse_timestamp(s) {
        return Ok(iso_z(dt));
    }
    Err(CoreError::Validation(format!(
        "'{field_name}' parameter '{s}' must be an RFC-3339 timestamp (e.g. 2026-06-18T07:00:00Z) or SQLite format (2026-06-18 07:00:00)"
    ))
    .into())
}

fn resolve_query_time_bounds(
    from_raw: Option<String>,
    to_raw: Option<String>,
    preset: Option<&str>,
) -> Result<(Option<String>, Option<String>), ApiError> {
    let mut from = from_raw
        .map(|s| parse_usage_timestamp(&s, "from"))
        .transpose()?;
    let mut to = to_raw
        .map(|s| parse_usage_timestamp(&s, "to"))
        .transpose()?;

    if let Some(p) = preset {
        if from.is_some() || to.is_some() {
            tracing::warn!(
                preset = %p,
                from = ?from,
                to = ?to,
                "UsageQuery: preset is set and will override explicit from/to"
            );
        }
        if let Some((pf, pt)) = resolve_preset(p)? {
            from = Some(pf);
            to = Some(pt);
        } else if p == "all_time" {
            from = None;
            to = None;
        }
    }

    if let (Some(f), Some(t)) = (&from, &to)
        && f > t
    {
        return Err(CoreError::Validation(format!("from ({f}) must be <= to ({t})")).into());
    }

    Ok((from, to))
}

impl UsageQuery {
    /// Project into a [`UsageFilter`]. An empty `provider_id` string
    /// surfaces here as a 400 via [`CoreError::Validation`].
    pub(crate) fn into_filter(self) -> Result<UsageFilter, ApiError> {
        let provider_id = parse_provider_filter(self.provider_id)?;
        let (from, to) = resolve_query_time_bounds(self.from, self.to, self.preset.as_deref())?;
        // An empty value or `all` means "no ownership filter"; anything else
        // must parse to a known kind instead of matching nothing silently.
        let key_kind = match self.api_key_kind.as_deref() {
            None | Some("" | "all") => None,
            Some(raw) => Some(
                raw.parse::<core_usage::analytics::filter::KeyKind>()
                    .map_err(|e| ApiError(CoreError::Validation(e)))?,
            ),
        };

        Ok(UsageFilter {
            from,
            to,
            provider_id,
            model_id: self.model_id,
            account_id: self.account_id.map(AccountId::new),
            combo_id: self.combo_id.map(ComboId),
            api_key_id: self.api_key_id.map(ApiKeyId),
            key_kind,
            exclude_models: parse_exclude_list(self.exclude_models.as_deref()),
            exclude_providers: parse_exclude_list(self.exclude_providers.as_deref()),
            scope_public: self.public_scope,
        })
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/handlers__admin__usage.rs"]
mod tests;
