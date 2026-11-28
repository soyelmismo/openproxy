//! Aggregation queries: summary, by_model, by_provider, monthly, by_day, by_account, by_status, errors.

use openproxy_types::Result;
use openproxy_types::ids::{AccountId, ProviderId};
use rusqlite::{Connection, Row, params_from_iter};
use serde::{Deserialize, Serialize};

use super::filter::{BuiltWhere, UsageFilter, as_u64, collect_rows, get_u64_col, to_params};

/// Aggregate roll-up of a filtered set of usage rows.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageSummary {
    /// Requests with at least one successful row (the KPI "requests").
    pub unique_requests: u64,
    /// All distinct requests in the window, successful or not.
    pub all_requests: u64,
    /// `all_requests - unique_requests`.
    pub failed_requests: u64,
    pub total_rows: u64,
    pub total_attempts: u64,
    pub winners: u64,
    pub losers: u64,
    pub errors: u64,
    pub total_prompt_tokens: i64,
    pub total_completion_tokens: i64,
    pub total_cached_tokens: i64,
    pub total_cost_usd: f64,
    pub avg_ttft_ms: Option<f64>,
    pub avg_total_ms: f64,
    pub avg_success_connect_ms: Option<f64>,
    pub avg_success_ttft_ms: Option<f64>,
    pub avg_success_total_ms: Option<f64>,
    pub rows_with_null_pricing: u64,
    /// Operator-only estimate for rows without a recorded cost; never included in total_cost_usd.
    pub reference_cost_usd: f64,
    pub reference_cost_rows: u64,
    pub avg_compression_savings_pct: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ByModelRow {
    pub provider_id: ProviderId,
    pub upstream_model_id: String,
    pub unique_requests: u64,
    pub total_rows: u64,
    pub winners: u64,
    pub total_prompt_tokens: i64,
    pub total_completion_tokens: i64,
    pub total_cached_tokens: i64,
    pub total_cost_usd: f64,
    pub avg_compression_savings_pct: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ByProviderRow {
    pub provider_id: String,
    pub unique_requests: u64,
    pub total_rows: u64,
    pub winners: u64,
    pub total_prompt_tokens: u64,
    pub total_completion_tokens: u64,
    pub total_cached_tokens: u64,
    pub total_cost_usd: f64,
    pub avg_compression_savings_pct: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct MonthlyByProviderRow {
    pub provider_id: String,
    pub month: String,
    pub unique_requests: u64,
    pub total_rows: u64,
    pub total_prompt_tokens: u64,
    pub total_completion_tokens: u64,
    pub total_cost_usd: f64,
}

#[derive(Debug, Clone, Serialize)]
pub struct ByDayRow {
    pub date: String,
    pub unique_requests: u64,
    pub total_rows: u64,
    pub total_prompt_tokens: u64,
    pub total_completion_tokens: u64,
    pub total_cost_usd: f64,
    pub errors: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ByAccountRow {
    pub account_id: AccountId,
    pub provider_id: ProviderId,
    pub unique_requests: u64,
    pub total_rows: u64,
    pub errors: u64,
    pub total_cost_usd: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ByStatusRow {
    pub status_code: u16,
    pub count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErrorRow {
    pub request_id: String,
    pub trace_id: String,
    pub provider_id: ProviderId,
    pub upstream_model_id: String,
    pub status_code: u16,
    pub error_msg_redacted: Option<String>,
    pub created_at: String,
}

fn row_to_usage_summary(row: &Row<'_>) -> rusqlite::Result<UsageSummary> {
    let unique_requests = as_u64(row.get(0)?, "unique_requests")?;
    let all_requests = as_u64(row.get(17)?, "all_requests")?;
    Ok(UsageSummary {
        unique_requests,
        all_requests,
        failed_requests: all_requests.saturating_sub(unique_requests),
        total_rows: as_u64(row.get(1)?, "total_rows")?,
        total_attempts: as_u64(row.get(2)?, "total_attempts")?,
        winners: as_u64(row.get::<_, Option<i64>>(3)?.unwrap_or(0), "winners")?,
        losers: as_u64(row.get::<_, Option<i64>>(4)?.unwrap_or(0), "losers")?,
        errors: as_u64(row.get::<_, Option<i64>>(5)?.unwrap_or(0), "errors")?,
        total_prompt_tokens: row.get(6)?,
        total_completion_tokens: row.get(7)?,
        total_cached_tokens: row.get(8)?,
        total_cost_usd: row.get(9)?,
        avg_ttft_ms: row.get(10)?,
        avg_total_ms: row.get(11)?,
        rows_with_null_pricing: as_u64(
            row.get::<_, Option<i64>>(12)?.unwrap_or(0),
            "rows_with_null_pricing",
        )?,
        reference_cost_usd: 0.0,
        reference_cost_rows: 0,
        avg_success_connect_ms: row.get(13)?,
        avg_success_ttft_ms: row.get(14)?,
        avg_success_total_ms: row.get(15)?,
        avg_compression_savings_pct: row.get(16)?,
    })
}

pub fn summary(conn: &Connection, f: &UsageFilter) -> Result<UsageSummary> {
    let w = BuiltWhere::from_filter(f);
    let sql = format!(
        "SELECT \
             COUNT(DISTINCT CASE WHEN status_code >= 200 AND status_code < 400 THEN request_id END) AS unique_requests, \
             COUNT(*) AS total_rows, \
             COUNT(DISTINCT trace_id) AS total_attempts, \
             SUM(CASE WHEN status_code >= 200 AND status_code < 400 AND race_lost = 0 THEN 1 ELSE 0 END) AS winners, \
             SUM(CASE WHEN race_lost = 1 THEN 1 ELSE 0 END) AS losers, \
             SUM(CASE WHEN status_code >= 400 OR (status_code = 0 AND (error_msg IS NULL OR error_msg != 'predict_skipped')) THEN 1 ELSE 0 END) AS errors, \
             COALESCE(SUM(CASE WHEN status_code >= 200 AND status_code < 400 THEN prompt_tokens ELSE 0 END), 0) AS total_prompt_tokens, \
             COALESCE(SUM(CASE WHEN status_code >= 200 AND status_code < 400 THEN completion_tokens ELSE 0 END), 0) AS total_completion_tokens, \
             COALESCE(SUM(CASE WHEN status_code >= 200 AND status_code < 400 THEN cached_tokens ELSE 0 END), 0) AS total_cached_tokens, \
             COALESCE(SUM(CASE WHEN status_code >= 200 AND status_code < 400 THEN cost_usd ELSE 0.0 END), 0.0) AS total_cost_usd, \
             AVG(ttft_ms) FILTER (WHERE status_code >= 200 AND status_code < 400 AND ttft_ms IS NOT NULL) AS avg_ttft_ms, \
             COALESCE(AVG(total_ms) FILTER (WHERE error_msg IS NULL OR error_msg != 'predict_skipped'), 0.0) AS avg_total_ms, \
             SUM(CASE WHEN cost_usd IS NULL AND prompt_tokens > 0 AND status_code >= 200 AND status_code < 400 THEN 1 ELSE 0 END) AS rows_with_null_pricing, \
             AVG(connect_ms) FILTER (WHERE status_code >= 200 AND status_code < 400 AND connect_ms IS NOT NULL) AS avg_success_connect_ms, \
             AVG(ttft_ms) FILTER (WHERE status_code >= 200 AND status_code < 400 AND ttft_ms IS NOT NULL) AS avg_success_ttft_ms, \
             AVG(total_ms) FILTER (WHERE status_code >= 200 AND status_code < 400 AND total_ms IS NOT NULL) AS avg_success_total_ms, \
             AVG(compression_savings_pct) FILTER (WHERE status_code >= 200 AND status_code < 400) AS avg_compression_savings_pct, \
             COUNT(DISTINCT request_id) AS all_requests \
         FROM usage {}",
        w.sql,
    );

    let mut stmt = conn
        .prepare(&sql)
        .map_err(openproxy_db::error::map_db_error)?;

    let params_slice = to_params(&w.params);
    let mut summary = stmt
        .query_row(
            params_from_iter(params_slice.iter().copied()),
            row_to_usage_summary,
        )
        .map_err(openproxy_db::error::map_db_error)?;

    // A reference is supplemental information, even for a zero estimate. Do
    // not clear the missing-cost count or alter accounting totals. The same
    // filter and usage population as the warning apply.
    if f.scope_public.is_none() && summary.rows_with_null_pricing > 0 {
        let sql = format!(
            "WITH filtered AS (
                 SELECT provider_id, upstream_model_id, prompt_tokens,
                        completion_tokens, cached_tokens, cost_usd, status_code, endpoint_kind
                 FROM usage {}
             ), candidates AS (
                 SELECT provider_id, upstream_model_id, prompt_tokens,
                        MAX(0, COALESCE(completion_tokens, 0)) AS output_tokens,
                        MIN(prompt_tokens, MAX(0, COALESCE(cached_tokens, 0))) AS cache_tokens
                 FROM filtered
                 WHERE cost_usd IS NULL AND prompt_tokens > 0
                   AND endpoint_kind IN ('chat', 'embedding')
                   AND status_code >= 200 AND status_code < 400
             )
             SELECT COUNT(*), COALESCE(SUM(
                 ((u.prompt_tokens - u.cache_tokens) * c.pricing_input_per_1m
                 + u.cache_tokens * COALESCE(c.pricing_cached_per_1m, c.pricing_input_per_1m)
                 + u.output_tokens * c.pricing_output_per_1m) / 1000000.0
             ), 0.0)
             FROM candidates u
             JOIN analytics_pricing_references r
               ON r.route_provider_id = u.provider_id AND r.route_model_id = u.upstream_model_id
             JOIN model_capabilities_sync c
               ON c.provider_id = r.catalog_provider_id AND c.model_id = r.catalog_model_id
             WHERE c.pricing_input_per_1m >= 0 AND c.pricing_output_per_1m >= 0
               AND COALESCE(c.pricing_cached_per_1m, 0) >= 0",
            w.sql
        );
        (summary.reference_cost_rows, summary.reference_cost_usd) = conn
            .prepare_cached(&sql)
            .and_then(|mut stmt| {
                stmt.query_row(params_from_iter(params_slice.iter().copied()), |row| {
                    Ok((as_u64(row.get(0)?, "reference_cost_rows")?, row.get(1)?))
                })
            })
            .map_err(openproxy_db::error::map_db_error)?;
    }
    Ok(summary)
}

fn row_to_by_model(row: &Row<'_>) -> rusqlite::Result<ByModelRow> {
    Ok(ByModelRow {
        provider_id: ProviderId::new(row.get::<_, String>(0)?),
        upstream_model_id: row.get(1)?,
        unique_requests: get_u64_col(row, 2, "unique_requests")?,
        total_rows: get_u64_col(row, 3, "total_rows")?,
        winners: get_u64_col(row, 4, "winners")?,
        total_prompt_tokens: row.get(5)?,
        total_completion_tokens: row.get(6)?,
        total_cached_tokens: row.get(7)?,
        total_cost_usd: row.get(8)?,
        avg_compression_savings_pct: row.get(9)?,
    })
}

/// Shared aggregate expressions for the per-entity rankings (by model,
/// by provider, monthly). Public and internal variants both emit the same
/// column order so the row parsers read by index stay valid.
const AGG_COLS: &str = "\
             COUNT(DISTINCT CASE WHEN status_code >= 200 AND status_code < 400 THEN request_id END) AS unique_requests, \
             COUNT(*) AS total_rows, \
             SUM(CASE WHEN status_code >= 200 AND status_code < 400 AND race_lost = 0 THEN 1 ELSE 0 END) AS winners, \
             COALESCE(SUM(CASE WHEN status_code >= 200 AND status_code < 400 THEN prompt_tokens ELSE 0 END), 0) AS total_prompt_tokens, \
             COALESCE(SUM(CASE WHEN status_code >= 200 AND status_code < 400 THEN completion_tokens ELSE 0 END), 0) AS total_completion_tokens, \
             COALESCE(SUM(CASE WHEN status_code >= 200 AND status_code < 400 THEN cached_tokens ELSE 0 END), 0) AS total_cached_tokens, \
             COALESCE(SUM(CASE WHEN status_code >= 200 AND status_code < 400 THEN cost_usd ELSE 0.0 END), 0.0) AS total_cost_usd, \
             AVG(compression_savings_pct) FILTER (WHERE status_code >= 200 AND status_code < 400) AS avg_compression_savings_pct";

/// FROM clause + joins for the public projection: combo rows resolve to the
/// combo alias, direct rows to the whitelisted catalog `model_id`.
const PUBLIC_FROM: &str = "\
         FROM usage \
         LEFT JOIN combos c ON c.id = usage.combo_id AND usage.combo_id > 0 \
         LEFT JOIN models m ON m.id = usage.model_row_id";

pub fn by_model(conn: &Connection, f: &UsageFilter) -> Result<Vec<ByModelRow>> {
    let w = BuiltWhere::from_filter(f);
    let (select, from, group, order) = if f.scope_public.is_some() {
        (
            format!(
                "SELECT \
             CASE WHEN usage.combo_id IS NOT NULL AND usage.combo_id > 0 THEN '' ELSE COALESCE(m.provider_id, '') END AS provider_id, \
             COALESCE(c.name, m.model_id) AS public_model, \
             {AGG_COLS}"
            ),
            PUBLIC_FROM.to_owned(),
            "GROUP BY 1, 2".to_owned(),
            "ORDER BY total_cost_usd DESC, 1 ASC, 2 ASC".to_owned(),
        )
    } else {
        (
            format!(
                "SELECT \
             provider_id, \
             upstream_model_id, \
             {AGG_COLS}"
            ),
            "FROM usage".to_owned(),
            "GROUP BY provider_id, upstream_model_id".to_owned(),
            "ORDER BY total_cost_usd DESC, provider_id ASC, upstream_model_id ASC".to_owned(),
        )
    };
    let sql = format!("{select} {from} {} {group} {order}", w.sql);

    let mut stmt = conn
        .prepare(&sql)
        .map_err(openproxy_db::error::map_db_error)?;

    let params_slice = to_params(&w.params);
    let rows = stmt
        .query_map(params_from_iter(params_slice), row_to_by_model)
        .map_err(openproxy_db::error::map_db_error)?;

    collect_rows(rows, "by_model")
}

fn row_to_by_provider(row: &Row<'_>) -> rusqlite::Result<ByProviderRow> {
    Ok(ByProviderRow {
        provider_id: row.get(0)?,
        unique_requests: get_u64_col(row, 1, "unique_requests")?,
        total_rows: get_u64_col(row, 2, "total_rows")?,
        winners: get_u64_col(row, 3, "winners")?,
        total_prompt_tokens: get_u64_col(row, 4, "total_prompt_tokens")?,
        total_completion_tokens: get_u64_col(row, 5, "total_completion_tokens")?,
        total_cached_tokens: get_u64_col(row, 6, "total_cached_tokens")?,
        total_cost_usd: row.get(7)?,
        avg_compression_savings_pct: row.get(8)?,
    })
}

pub fn by_provider(conn: &Connection, f: &UsageFilter) -> Result<Vec<ByProviderRow>> {
    let w = BuiltWhere::from_filter(f);
    // Public projection: the "provider" is the public name (combo alias for
    // combo rows, whitelisted catalog model_id for direct rows). Internal
    // upstream providers never leave the server.
    let sql = if f.scope_public.is_some() {
        format!(
            "SELECT \
             COALESCE(c.name, m.model_id) AS provider_id, \
             {AGG_COLS} \
         {PUBLIC_FROM} {} \
         GROUP BY 1 \
         ORDER BY total_cost_usd DESC, 1 ASC",
            w.sql,
        )
    } else {
        format!(
            "SELECT \
             provider_id, \
             {AGG_COLS} \
         FROM usage {} \
         GROUP BY provider_id \
         ORDER BY total_cost_usd DESC, provider_id ASC",
            w.sql,
        )
    };

    let mut stmt = conn
        .prepare(&sql)
        .map_err(openproxy_db::error::map_db_error)?;

    let params_slice = to_params(&w.params);
    let rows = stmt
        .query_map(params_from_iter(params_slice), row_to_by_provider)
        .map_err(openproxy_db::error::map_db_error)?;

    collect_rows(rows, "by_provider")
}

pub fn monthly_by_provider(
    conn: &Connection,
    f: &UsageFilter,
) -> Result<Vec<MonthlyByProviderRow>> {
    let w = BuiltWhere::from_filter(f);
    let sql = if f.scope_public.is_some() {
        format!(
            "SELECT \
             COALESCE(c.name, m.model_id) AS provider_id, \
             strftime('%Y-%m', usage.created_at) AS month, \
             COUNT(DISTINCT CASE WHEN status_code >= 200 AND status_code < 400 THEN request_id END) AS unique_requests, \
             COUNT(*) AS total_rows, \
             COALESCE(SUM(CASE WHEN status_code >= 200 AND status_code < 400 THEN prompt_tokens ELSE 0 END), 0) AS total_prompt_tokens, \
             COALESCE(SUM(CASE WHEN status_code >= 200 AND status_code < 400 THEN completion_tokens ELSE 0 END), 0) AS total_completion_tokens, \
             COALESCE(SUM(CASE WHEN status_code >= 200 AND status_code < 400 THEN cost_usd ELSE 0.0 END), 0.0) AS total_cost_usd \
         {PUBLIC_FROM} {} \
         GROUP BY 1, 2 \
         ORDER BY month ASC, total_cost_usd DESC, 1 ASC",
            w.sql,
        )
    } else {
        format!(
            "SELECT \
             provider_id, \
             strftime('%Y-%m', created_at) AS month, \
             COUNT(DISTINCT CASE WHEN status_code >= 200 AND status_code < 400 THEN request_id END) AS unique_requests, \
             COUNT(*) AS total_rows, \
             COALESCE(SUM(CASE WHEN status_code >= 200 AND status_code < 400 THEN prompt_tokens ELSE 0 END), 0) AS total_prompt_tokens, \
             COALESCE(SUM(CASE WHEN status_code >= 200 AND status_code < 400 THEN completion_tokens ELSE 0 END), 0) AS total_completion_tokens, \
             COALESCE(SUM(CASE WHEN status_code >= 200 AND status_code < 400 THEN cost_usd ELSE 0.0 END), 0.0) AS total_cost_usd \
         FROM usage {} \
         GROUP BY provider_id, strftime('%Y-%m', created_at) \
         ORDER BY month ASC, total_cost_usd DESC, provider_id ASC",
            w.sql,
        )
    };

    let mut stmt = conn
        .prepare(&sql)
        .map_err(openproxy_db::error::map_db_error)?;

    let params_slice = to_params(&w.params);
    let rows = stmt
        .query_map(params_from_iter(params_slice), |row| {
            Ok(MonthlyByProviderRow {
                provider_id: row.get(0)?,
                month: row.get(1)?,
                unique_requests: get_u64_col(row, 2, "unique_requests")?,
                total_rows: get_u64_col(row, 3, "total_rows")?,
                total_prompt_tokens: get_u64_col(row, 4, "total_prompt_tokens")?,
                total_completion_tokens: get_u64_col(row, 5, "total_completion_tokens")?,
                total_cost_usd: row.get(6)?,
            })
        })
        .map_err(openproxy_db::error::map_db_error)?;

    collect_rows(rows, "monthly_by_provider")
}

pub fn by_day(conn: &Connection, f: &UsageFilter) -> Result<Vec<ByDayRow>> {
    let w = BuiltWhere::from_filter(f);
    let sql = format!(
        "SELECT \
             strftime('%Y-%m-%d', created_at) AS date, \
             COUNT(DISTINCT CASE WHEN status_code >= 200 AND status_code < 400 THEN request_id END) AS unique_requests, \
             COUNT(*) AS total_rows, \
             COALESCE(SUM(CASE WHEN status_code >= 200 AND status_code < 400 THEN prompt_tokens ELSE 0 END), 0) AS total_prompt_tokens, \
             COALESCE(SUM(CASE WHEN status_code >= 200 AND status_code < 400 THEN completion_tokens ELSE 0 END), 0) AS total_completion_tokens, \
             COALESCE(SUM(CASE WHEN status_code >= 200 AND status_code < 400 THEN cost_usd ELSE 0.0 END), 0.0) AS total_cost_usd, \
             SUM(CASE WHEN status_code >= 400 THEN 1 ELSE 0 END) AS errors \
         FROM usage {} \
         GROUP BY strftime('%Y-%m-%d', created_at) \
         ORDER BY date ASC",
        w.sql,
    );

    let mut stmt = conn
        .prepare(&sql)
        .map_err(openproxy_db::error::map_db_error)?;

    let params_slice = to_params(&w.params);
    let rows = stmt
        .query_map(params_from_iter(params_slice), |row| {
            Ok(ByDayRow {
                date: row.get(0)?,
                unique_requests: get_u64_col(row, 1, "unique_requests")?,
                total_rows: get_u64_col(row, 2, "total_rows")?,
                total_prompt_tokens: get_u64_col(row, 3, "total_prompt_tokens")?,
                total_completion_tokens: get_u64_col(row, 4, "total_completion_tokens")?,
                total_cost_usd: row.get(5)?,
                errors: as_u64(row.get::<_, Option<i64>>(6)?.unwrap_or(0), "errors")?,
            })
        })
        .map_err(openproxy_db::error::map_db_error)?;

    collect_rows(rows, "by_day")
}

pub fn by_account(conn: &Connection, f: &UsageFilter) -> Result<Vec<ByAccountRow>> {
    let w = BuiltWhere::from_filter(f);
    let where_clause = if w.sql.is_empty() {
        "WHERE account_id IS NOT NULL".to_string()
    } else {
        format!("{} AND account_id IS NOT NULL", w.sql)
    };

    let sql = format!(
        "SELECT \
             account_id, \
             provider_id, \
             COUNT(DISTINCT CASE WHEN status_code >= 200 AND status_code < 400 THEN request_id END) AS unique_requests, \
             COUNT(*) AS total_rows, \
             SUM(CASE WHEN status_code >= 400 THEN 1 ELSE 0 END) AS errors, \
             COALESCE(SUM(CASE WHEN status_code >= 200 AND status_code < 400 THEN cost_usd ELSE 0.0 END), 0.0) AS total_cost_usd \
         FROM usage {where_clause} \
         GROUP BY account_id, provider_id \
         ORDER BY total_cost_usd DESC, account_id ASC"
    );

    let mut stmt = conn
        .prepare(&sql)
        .map_err(openproxy_db::error::map_db_error)?;

    let params_slice = to_params(&w.params);
    let rows = stmt
        .query_map(params_from_iter(params_slice), |row| {
            let aid: i64 = row.get(0)?;
            let pid: String = row.get(1)?;
            Ok(ByAccountRow {
                account_id: AccountId(aid),
                provider_id: ProviderId::new(pid),
                unique_requests: get_u64_col(row, 2, "unique_requests")?,
                total_rows: get_u64_col(row, 3, "total_rows")?,
                errors: as_u64(row.get::<_, Option<i64>>(4)?.unwrap_or(0), "errors")?,
                total_cost_usd: row.get(5)?,
            })
        })
        .map_err(openproxy_db::error::map_db_error)?;

    collect_rows(rows, "by_account")
}

/// Health of one combo at request granularity.
///
/// A request counts as **successful** when at least one of its attempts
/// produced a 2xx/3xx response, and as a **client-visible error** when none
/// did (the combo exhausted its targets and never covered the request).
/// Retries are not errors: they only raise `total_attempts`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ByComboRow {
    pub combo_id: i64,
    pub combo_name: String,
    /// Distinct requests routed through the combo.
    pub requests: u64,
    /// Requests with at least one successful attempt.
    pub ok_requests: u64,
    /// Requests that never got a successful attempt (client saw an error).
    pub error_requests: u64,
    /// Sum of attempts across every request (retries included).
    pub total_attempts: u64,
    pub success_rate_pct: f64,
    pub error_rate_pct: f64,
    /// Attempts per request (1.0 = every request succeeded first try).
    pub avg_attempts: f64,
    /// Mean wall-clock ms of a *successful* request, summed across the
    /// attempts it consumed (what the client actually waited).
    pub avg_ok_ms: Option<f64>,
    /// Mean wall-clock ms of a request the combo never covered: the full
    /// time spent exhausting targets before the client got the error.
    pub avg_error_ms: Option<f64>,
}

/// Combo health: success rate and client-visible error rate per combo.
///
/// The aggregate is computed over *requests*, not rows: `usage` stores one
/// row per attempt, so grouping by `request_id` first is what separates
/// "the combo retried and recovered" from "the combo never covered it".
pub fn by_combo(conn: &Connection, f: &UsageFilter) -> Result<Vec<ByComboRow>> {
    let w = BuiltWhere::from_filter(f);
    let sep = if w.sql.is_empty() { "WHERE" } else { "AND" };
    let sql = format!(
        "WITH req AS ( \
             SELECT request_id, combo_id, \
                    MAX(CASE WHEN status_code >= 200 AND status_code < 400 THEN 1 ELSE 0 END) AS ok, \
                    COUNT(*) AS attempts, \
                    COALESCE(SUM(COALESCE(total_ms, 0)), 0) AS waited_ms \
             FROM usage {where_sql} \
             {sep} request_id IS NOT NULL \
             GROUP BY request_id, combo_id \
         ) \
         SELECT r.combo_id, COALESCE(c.name, '') AS combo_name, \
                COUNT(*) AS requests, \
                SUM(r.ok) AS ok_requests, \
                COUNT(*) - SUM(r.ok) AS error_requests, \
                SUM(r.attempts) AS total_attempts, \
                ROUND(100.0 * SUM(r.ok) / COUNT(*), 2) AS success_rate_pct, \
                ROUND(100.0 * (COUNT(*) - SUM(r.ok)) / COUNT(*), 2) AS error_rate_pct, \
                ROUND(1.0 * SUM(r.attempts) / COUNT(*), 2) AS avg_attempts, \
                AVG(CASE WHEN r.ok = 1 THEN r.waited_ms END) AS avg_ok_ms, \
                AVG(CASE WHEN r.ok = 0 THEN r.waited_ms END) AS avg_error_ms \
         FROM req r \
         LEFT JOIN combos c ON c.id = r.combo_id \
         WHERE r.combo_id IS NOT NULL AND r.combo_id > 0 \
         GROUP BY r.combo_id, c.name \
         ORDER BY requests DESC, r.combo_id ASC",
        where_sql = w.sql,
        sep = sep,
    );

    let mut stmt = conn
        .prepare(&sql)
        .map_err(openproxy_db::error::map_db_error)?;
    let params_slice = to_params(&w.params);
    let rows = stmt
        .query_map(params_from_iter(params_slice), |row| {
            Ok(ByComboRow {
                combo_id: row.get(0)?,
                combo_name: row.get(1)?,
                requests: get_u64_col(row, 2, "requests")?,
                ok_requests: get_u64_col(row, 3, "ok_requests")?,
                error_requests: get_u64_col(row, 4, "error_requests")?,
                total_attempts: get_u64_col(row, 5, "total_attempts")?,
                success_rate_pct: row.get(6)?,
                error_rate_pct: row.get(7)?,
                avg_attempts: row.get(8)?,
                avg_ok_ms: row.get(9)?,
                avg_error_ms: row.get(10)?,
            })
        })
        .map_err(openproxy_db::error::map_db_error)?;

    collect_rows(rows, "by_combo")
}

pub fn by_status(conn: &Connection, f: &UsageFilter) -> Result<Vec<ByStatusRow>> {
    let w = BuiltWhere::from_filter(f);
    let sql = format!(
        "SELECT status_code, COUNT(*) AS count \
         FROM usage {} \
         GROUP BY status_code \
         ORDER BY count DESC, status_code ASC",
        w.sql,
    );

    let mut stmt = conn
        .prepare(&sql)
        .map_err(openproxy_db::error::map_db_error)?;

    let params_slice = to_params(&w.params);
    let rows = stmt
        .query_map(params_from_iter(params_slice), |row| {
            let status_code_i: i64 = row.get(0)?;
            let count: i64 = row.get(1)?;
            let status_code = u16::try_from(status_code_i).map_err(|_| {
                rusqlite::Error::FromSqlConversionFailure(
                    0,
                    rusqlite::types::Type::Integer,
                    Box::new(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "status_code out of u16 range",
                    )),
                )
            })?;
            Ok(ByStatusRow {
                status_code,
                count: as_u64(count, "count")?,
            })
        })
        .map_err(openproxy_db::error::map_db_error)?;

    collect_rows(rows, "by_status")
}

pub fn errors(conn: &Connection, f: &UsageFilter, limit: u32) -> Result<Vec<ErrorRow>> {
    let w = BuiltWhere::from_filter(f);
    let where_clause = if w.sql.is_empty() {
        "WHERE status_code >= 400".to_string()
    } else {
        format!("{} AND status_code >= 400", w.sql)
    };

    let limit_param: i64 = i64::from(limit);
    let sql = if f.scope_public.is_some() {
        // Row-level public projection: same index layout, internals replaced
        // by the public name (combo alias / whitelisted catalog entry).
        format!(
            "SELECT request_id, trace_id, \
                CASE WHEN usage.combo_id IS NOT NULL AND usage.combo_id > 0 THEN '' ELSE COALESCE(m.provider_id, '') END AS provider_id, \
                COALESCE(c.name, m.model_id) AS upstream_model_id, status_code, \
                error_msg_redacted, usage.created_at \
         {PUBLIC_FROM} {where_clause} \
         ORDER BY usage.created_at DESC, usage.id DESC \
         LIMIT ?"
        )
    } else {
        format!(
            "SELECT request_id, trace_id, provider_id, upstream_model_id, status_code, \
                error_msg_redacted, created_at \
         FROM usage {where_clause} \
         ORDER BY created_at DESC, id DESC \
         LIMIT ?"
        )
    };

    let mut all_params: Vec<Box<dyn rusqlite::ToSql>> = Vec::with_capacity(w.params.len() + 1);
    for p in w.params {
        all_params.push(p);
    }
    all_params.push(Box::new(limit_param));
    let params_slice = to_params(&all_params);

    let mut stmt = conn
        .prepare(&sql)
        .map_err(openproxy_db::error::map_db_error)?;

    let rows = stmt
        .query_map(params_from_iter(params_slice), |row| {
            let pid: String = row.get(2)?;
            let status_i: i64 = row.get(4)?;
            let status_code = u16::try_from(status_i).map_err(|_| {
                rusqlite::Error::FromSqlConversionFailure(
                    4,
                    rusqlite::types::Type::Integer,
                    Box::new(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "status_code out of u16 range",
                    )),
                )
            })?;
            Ok(ErrorRow {
                request_id: row.get(0)?,
                trace_id: row.get(1)?,
                provider_id: ProviderId::new(pid),
                upstream_model_id: row.get(3)?,
                status_code,
                error_msg_redacted: row.get(5)?,
                created_at: row.get(6)?,
            })
        })
        .map_err(openproxy_db::error::map_db_error)?;

    collect_rows(rows, "errors")
}
