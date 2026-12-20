//! Atomic three-tier usage rollup & pruning maintenance.
//!
//! Guarantees strict disjointness between:
//! 1. `usage` (hot per-request rows)
//! 2. `usage_daily_rollups` (warm daily aggregates, `WITHOUT ROWID, STRICT`)
//! 3. `usage_monthly_rollups` (cold monthly aggregates, `WITHOUT ROWID, STRICT`)
//!
//! Because consolidation and deletion run inside a single `BEGIN IMMEDIATE`
//! transaction with the exact same cutoff predicate, rows are never lost and
//! never double-counted when analytics queries union the three tiers.

use openproxy_types::Result;
use rusqlite::{Connection, params};

/// Dictionary kind for `provider_id` in `analytics_dim_dict`.
pub const DIM_KIND_PROVIDER: i64 = 1;
/// Dictionary kind for `upstream_model_id` in `analytics_dim_dict`.
pub const DIM_KIND_MODEL: i64 = 2;

/// Summary returned by [`rollup_and_prune_usage_rows`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RollupPruneReport {
    /// Number of raw `usage` rows deleted after being consolidated into `usage_daily_rollups`.
    pub pruned_usage_rows: usize,
    /// Number of daily rollup buckets inserted or updated in this pass.
    pub upserted_daily_buckets: usize,
}

/// Summary returned by [`compact_daily_to_monthly`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MonthlyCompactReport {
    /// Number of daily rollup rows deleted after being folded into `usage_monthly_rollups`.
    pub compacted_daily_rows: usize,
    /// Number of monthly rollup buckets inserted or updated in this pass.
    pub upserted_monthly_buckets: usize,
}

const INTERN_PROVIDERS_SQL: &str = "\
INSERT OR IGNORE INTO analytics_dim_dict (kind, val)
SELECT DISTINCT ?1, provider_id
FROM usage
WHERE created_at <= ?2";

const INTERN_MODELS_SQL: &str = "\
INSERT OR IGNORE INTO analytics_dim_dict (kind, val)
SELECT DISTINCT ?1, upstream_model_id
FROM usage
WHERE created_at <= ?2";

const UPSERT_DAILY_ROLLUPS_SQL: &str = "\
INSERT INTO usage_daily_rollups (
    day_num,
    api_key_id,
    provider_sym,
    model_sym,
    account_id,
    combo_id,
    model_row_id,
    unique_requests,
    all_requests,
    total_rows,
    total_attempts,
    winners,
    losers,
    errors,
    prompt_tokens,
    completion_tokens,
    cached_tokens,
    cost_micros,
    rows_with_null_pricing,
    total_ms_sum,
    total_ms_count,
    success_connect_ms_sum,
    success_connect_ms_count,
    success_ttft_ms_sum,
    success_ttft_ms_count,
    success_total_ms_sum,
    success_total_ms_count,
    compression_pct_x100_sum,
    compression_pct_count
)
SELECT
    CAST(strftime('%s', date(u.created_at)) AS INTEGER) / 86400 AS day_num,
    COALESCE(u.api_key_id, 0) AS api_key_id,
    dp.id AS provider_sym,
    dm.id AS model_sym,
    COALESCE(u.account_id, 0) AS account_id,
    COALESCE(u.combo_id, 0) AS combo_id,
    COALESCE(u.model_row_id, 0) AS model_row_id,
    COUNT(DISTINCT CASE WHEN u.status_code >= 200 AND u.status_code < 400 THEN u.request_id END),
    COUNT(DISTINCT u.request_id),
    COUNT(*),
    COUNT(DISTINCT u.trace_id),
    SUM(CASE WHEN u.status_code >= 200 AND u.status_code < 400 AND u.race_lost = 0 THEN 1 ELSE 0 END),
    SUM(CASE WHEN u.race_lost = 1 THEN 1 ELSE 0 END),
    SUM(CASE WHEN u.status_code >= 400 OR (u.status_code = 0 AND (u.error_msg IS NULL OR u.error_msg != 'predict_skipped')) THEN 1 ELSE 0 END),
    COALESCE(SUM(CASE WHEN u.status_code >= 200 AND u.status_code < 400 THEN u.prompt_tokens ELSE 0 END), 0),
    COALESCE(SUM(CASE WHEN u.status_code >= 200 AND u.status_code < 400 THEN u.completion_tokens ELSE 0 END), 0),
    COALESCE(SUM(CASE WHEN u.status_code >= 200 AND u.status_code < 400 THEN u.cached_tokens ELSE 0 END), 0),
    COALESCE(SUM(CASE WHEN u.status_code >= 200 AND u.status_code < 400 AND u.cost_usd IS NOT NULL THEN CAST(ROUND(u.cost_usd * 1000000.0) AS INTEGER) ELSE 0 END), 0),
    SUM(CASE WHEN u.cost_usd IS NULL AND u.prompt_tokens > 0 AND u.status_code >= 200 AND u.status_code < 400 THEN 1 ELSE 0 END),
    COALESCE(SUM(CASE WHEN u.error_msg IS NULL OR u.error_msg != 'predict_skipped' THEN u.total_ms ELSE 0 END), 0),
    SUM(CASE WHEN u.error_msg IS NULL OR u.error_msg != 'predict_skipped' THEN 1 ELSE 0 END),
    COALESCE(SUM(CASE WHEN u.status_code >= 200 AND u.status_code < 400 AND u.connect_ms IS NOT NULL THEN u.connect_ms ELSE 0 END), 0),
    SUM(CASE WHEN u.status_code >= 200 AND u.status_code < 400 AND u.connect_ms IS NOT NULL THEN 1 ELSE 0 END),
    COALESCE(SUM(CASE WHEN u.status_code >= 200 AND u.status_code < 400 AND u.ttft_ms IS NOT NULL THEN u.ttft_ms ELSE 0 END), 0),
    SUM(CASE WHEN u.status_code >= 200 AND u.status_code < 400 AND u.ttft_ms IS NOT NULL THEN 1 ELSE 0 END),
    COALESCE(SUM(CASE WHEN u.status_code >= 200 AND u.status_code < 400 AND u.total_ms IS NOT NULL THEN u.total_ms ELSE 0 END), 0),
    SUM(CASE WHEN u.status_code >= 200 AND u.status_code < 400 AND u.total_ms IS NOT NULL THEN 1 ELSE 0 END),
    COALESCE(SUM(CASE WHEN u.status_code >= 200 AND u.status_code < 400 AND u.compression_savings_pct IS NOT NULL THEN CAST(ROUND(u.compression_savings_pct * 100.0) AS INTEGER) ELSE 0 END), 0),
    SUM(CASE WHEN u.status_code >= 200 AND u.status_code < 400 AND u.compression_savings_pct IS NOT NULL THEN 1 ELSE 0 END)
FROM usage u
JOIN analytics_dim_dict dp ON dp.kind = ?1 AND dp.val = u.provider_id
JOIN analytics_dim_dict dm ON dm.kind = ?2 AND dm.val = u.upstream_model_id
WHERE u.created_at <= ?3
GROUP BY
    day_num,
    COALESCE(u.api_key_id, 0),
    dp.id,
    dm.id,
    COALESCE(u.account_id, 0),
    COALESCE(u.combo_id, 0),
    COALESCE(u.model_row_id, 0)
ON CONFLICT (day_num, api_key_id, provider_sym, model_sym, account_id, combo_id, model_row_id)
DO UPDATE SET
    unique_requests          = usage_daily_rollups.unique_requests          + excluded.unique_requests,
    all_requests             = usage_daily_rollups.all_requests             + excluded.all_requests,
    total_rows               = usage_daily_rollups.total_rows               + excluded.total_rows,
    total_attempts           = usage_daily_rollups.total_attempts           + excluded.total_attempts,
    winners                  = usage_daily_rollups.winners                  + excluded.winners,
    losers                   = usage_daily_rollups.losers                   + excluded.losers,
    errors                   = usage_daily_rollups.errors                   + excluded.errors,
    prompt_tokens            = usage_daily_rollups.prompt_tokens            + excluded.prompt_tokens,
    completion_tokens        = usage_daily_rollups.completion_tokens        + excluded.completion_tokens,
    cached_tokens            = usage_daily_rollups.cached_tokens            + excluded.cached_tokens,
    cost_micros              = usage_daily_rollups.cost_micros              + excluded.cost_micros,
    rows_with_null_pricing   = usage_daily_rollups.rows_with_null_pricing   + excluded.rows_with_null_pricing,
    total_ms_sum             = usage_daily_rollups.total_ms_sum             + excluded.total_ms_sum,
    total_ms_count           = usage_daily_rollups.total_ms_count           + excluded.total_ms_count,
    success_connect_ms_sum   = usage_daily_rollups.success_connect_ms_sum   + excluded.success_connect_ms_sum,
    success_connect_ms_count = usage_daily_rollups.success_connect_ms_count + excluded.success_connect_ms_count,
    success_ttft_ms_sum      = usage_daily_rollups.success_ttft_ms_sum      + excluded.success_ttft_ms_sum,
    success_ttft_ms_count    = usage_daily_rollups.success_ttft_ms_count    + excluded.success_ttft_ms_count,
    success_total_ms_sum     = usage_daily_rollups.success_total_ms_sum     + excluded.success_total_ms_sum,
    success_total_ms_count   = usage_daily_rollups.success_total_ms_count   + excluded.success_total_ms_count,
    compression_pct_x100_sum = usage_daily_rollups.compression_pct_x100_sum + excluded.compression_pct_x100_sum,
    compression_pct_count    = usage_daily_rollups.compression_pct_count    + excluded.compression_pct_count";

const UPSERT_MONTHLY_ROLLUPS_SQL: &str = "\
INSERT INTO usage_monthly_rollups (
    month_num,
    api_key_id,
    provider_sym,
    model_sym,
    account_id,
    combo_id,
    model_row_id,
    unique_requests,
    all_requests,
    total_rows,
    total_attempts,
    winners,
    losers,
    errors,
    prompt_tokens,
    completion_tokens,
    cached_tokens,
    cost_micros,
    rows_with_null_pricing,
    total_ms_sum,
    total_ms_count,
    success_connect_ms_sum,
    success_connect_ms_count,
    success_ttft_ms_sum,
    success_ttft_ms_count,
    success_total_ms_sum,
    success_total_ms_count,
    compression_pct_x100_sum,
    compression_pct_count
)
SELECT
    CAST(strftime('%Y', day_num * 86400, 'unixepoch') AS INTEGER) * 100
        + CAST(strftime('%m', day_num * 86400, 'unixepoch') AS INTEGER) AS month_num,
    api_key_id,
    provider_sym,
    model_sym,
    account_id,
    combo_id,
    model_row_id,
    SUM(unique_requests),
    SUM(all_requests),
    SUM(total_rows),
    SUM(total_attempts),
    SUM(winners),
    SUM(losers),
    SUM(errors),
    SUM(prompt_tokens),
    SUM(completion_tokens),
    SUM(cached_tokens),
    SUM(cost_micros),
    SUM(rows_with_null_pricing),
    SUM(total_ms_sum),
    SUM(total_ms_count),
    SUM(success_connect_ms_sum),
    SUM(success_connect_ms_count),
    SUM(success_ttft_ms_sum),
    SUM(success_ttft_ms_count),
    SUM(success_total_ms_sum),
    SUM(success_total_ms_count),
    SUM(compression_pct_x100_sum),
    SUM(compression_pct_count)
FROM usage_daily_rollups
WHERE day_num < ?1
GROUP BY
    month_num,
    api_key_id,
    provider_sym,
    model_sym,
    account_id,
    combo_id,
    model_row_id
ON CONFLICT (month_num, api_key_id, provider_sym, model_sym, account_id, combo_id, model_row_id)
DO UPDATE SET
    unique_requests          = usage_monthly_rollups.unique_requests          + excluded.unique_requests,
    all_requests             = usage_monthly_rollups.all_requests             + excluded.all_requests,
    total_rows               = usage_monthly_rollups.total_rows               + excluded.total_rows,
    total_attempts           = usage_monthly_rollups.total_attempts           + excluded.total_attempts,
    winners                  = usage_monthly_rollups.winners                  + excluded.winners,
    losers                   = usage_monthly_rollups.losers                   + excluded.losers,
    errors                   = usage_monthly_rollups.errors                   + excluded.errors,
    prompt_tokens            = usage_monthly_rollups.prompt_tokens            + excluded.prompt_tokens,
    completion_tokens        = usage_monthly_rollups.completion_tokens        + excluded.completion_tokens,
    cached_tokens            = usage_monthly_rollups.cached_tokens            + excluded.cached_tokens,
    cost_micros              = usage_monthly_rollups.cost_micros              + excluded.cost_micros,
    rows_with_null_pricing   = usage_monthly_rollups.rows_with_null_pricing   + excluded.rows_with_null_pricing,
    total_ms_sum             = usage_monthly_rollups.total_ms_sum             + excluded.total_ms_sum,
    total_ms_count           = usage_monthly_rollups.total_ms_count           + excluded.total_ms_count,
    success_connect_ms_sum   = usage_monthly_rollups.success_connect_ms_sum   + excluded.success_connect_ms_sum,
    success_connect_ms_count = usage_monthly_rollups.success_connect_ms_count + excluded.success_connect_ms_count,
    success_ttft_ms_sum      = usage_monthly_rollups.success_ttft_ms_sum      + excluded.success_ttft_ms_sum,
    success_ttft_ms_count    = usage_monthly_rollups.success_ttft_ms_count    + excluded.success_ttft_ms_count,
    success_total_ms_sum     = usage_monthly_rollups.success_total_ms_sum     + excluded.success_total_ms_sum,
    success_total_ms_count   = usage_monthly_rollups.success_total_ms_count   + excluded.success_total_ms_count,
    compression_pct_x100_sum = usage_monthly_rollups.compression_pct_x100_sum + excluded.compression_pct_x100_sum,
    compression_pct_count    = usage_monthly_rollups.compression_pct_count    + excluded.compression_pct_count";

/// Atomically consolidates `usage` rows older than `retention_days` into
/// `usage_daily_rollups` and deletes those exact rows from `usage`.
///
/// When `retention_days <= 0`, this is a no-op returning zeros.
pub fn rollup_and_prune_usage_rows(
    conn: &Connection,
    retention_days: i64,
) -> Result<RollupPruneReport> {
    if retention_days <= 0 {
        return Ok(RollupPruneReport::default());
    }
    let now_rfc3339 = chrono::Utc::now().to_rfc3339();
    rollup_and_prune_usage_rows_at(conn, retention_days, &now_rfc3339)
}

/// Deterministic inner helper accepting `now_rfc3339` for testing.
pub fn rollup_and_prune_usage_rows_at(
    conn: &Connection,
    retention_days: i64,
    now_rfc3339: &str,
) -> Result<RollupPruneReport> {
    if retention_days <= 0 {
        return Ok(RollupPruneReport::default());
    }

    crate::immediate_transaction(conn, |tx| {
        let cutoff: String = tx
            .query_row(
                "SELECT datetime(?1, ?2)",
                params![now_rfc3339, format!("-{retention_days} days")],
                |r| r.get(0),
            )
            .map_err(crate::error::map_db_error)?;

        let has_rows: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM usage WHERE created_at <= ?1)",
                params![&cutoff],
                |r| r.get(0),
            )
            .map_err(crate::error::map_db_error)?;

        if !has_rows {
            return Ok(RollupPruneReport::default());
        }

        tx.execute(INTERN_PROVIDERS_SQL, params![DIM_KIND_PROVIDER, &cutoff])
            .map_err(crate::error::map_db_error)?;
        tx.execute(INTERN_MODELS_SQL, params![DIM_KIND_MODEL, &cutoff])
            .map_err(crate::error::map_db_error)?;

        let upserted_daily_buckets = tx
            .execute(
                UPSERT_DAILY_ROLLUPS_SQL,
                params![DIM_KIND_PROVIDER, DIM_KIND_MODEL, &cutoff],
            )
            .map_err(crate::error::map_db_error)?;

        let pruned_usage_rows = tx
            .execute("DELETE FROM usage WHERE created_at <= ?1", params![&cutoff])
            .map_err(crate::error::map_db_error)?;

        Ok(RollupPruneReport {
            pruned_usage_rows,
            upserted_daily_buckets,
        })
    })
}

/// Atomically compacts complete past months in `usage_daily_rollups` older than
/// `daily_retention_days` into `usage_monthly_rollups` and deletes the compacted
/// daily rows.
///
/// Only full calendar months strictly before the month containing
/// `now - daily_retention_days` are compacted, so a calendar month is never
/// split across daily and monthly tables.
pub fn compact_daily_to_monthly(
    conn: &Connection,
    daily_retention_days: i64,
) -> Result<MonthlyCompactReport> {
    if daily_retention_days <= 0 {
        return Ok(MonthlyCompactReport::default());
    }
    let now_rfc3339 = chrono::Utc::now().to_rfc3339();
    compact_daily_to_monthly_at(conn, daily_retention_days, &now_rfc3339)
}

/// Deterministic inner helper accepting `now_rfc3339` for testing.
pub fn compact_daily_to_monthly_at(
    conn: &Connection,
    daily_retention_days: i64,
    now_rfc3339: &str,
) -> Result<MonthlyCompactReport> {
    if daily_retention_days <= 0 {
        return Ok(MonthlyCompactReport::default());
    }

    crate::immediate_transaction(conn, |tx| {
        let cutoff_day_num: i64 = tx
            .query_row(
                "SELECT CAST(strftime('%s', date(?1, ?2, 'start of month')) AS INTEGER) / 86400",
                params![now_rfc3339, format!("-{daily_retention_days} days")],
                |r| r.get(0),
            )
            .map_err(crate::error::map_db_error)?;

        let has_rows: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM usage_daily_rollups WHERE day_num < ?1)",
                params![cutoff_day_num],
                |r| r.get(0),
            )
            .map_err(crate::error::map_db_error)?;

        if !has_rows {
            return Ok(MonthlyCompactReport::default());
        }

        let upserted_monthly_buckets = tx
            .execute(UPSERT_MONTHLY_ROLLUPS_SQL, params![cutoff_day_num])
            .map_err(crate::error::map_db_error)?;

        let compacted_daily_rows = tx
            .execute(
                "DELETE FROM usage_daily_rollups WHERE day_num < ?1",
                params![cutoff_day_num],
            )
            .map_err(crate::error::map_db_error)?;

        Ok(MonthlyCompactReport {
            compacted_daily_rows,
            upserted_monthly_buckets,
        })
    })
}

#[cfg(test)]
#[path = "../tests/unit/usage_rollups_tests.rs"]
mod tests;
