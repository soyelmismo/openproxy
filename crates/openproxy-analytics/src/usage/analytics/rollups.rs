//! Query and merge helpers for `usage_daily_rollups` and `usage_monthly_rollups`.
//!
//! Because `usage`, `usage_daily_rollups`, and `usage_monthly_rollups` are
//! strictly disjoint (guaranteed by atomic transactions in `openproxy-db`),
//! each analytics aggregate queries the hot `usage` table as before and merges
//! the matching rollup buckets from both warm (daily) and cold (monthly) tiers.

use std::collections::HashMap;

use openproxy_types::Result;
use openproxy_types::ids::{AccountId, ProviderId};
use rusqlite::{Connection, params_from_iter};

use super::aggregates::{
    ByAccountRow, ByComboRow, ByDayRow, ByModelRow, ByProviderRow, MonthlyByProviderRow,
    UsageSummary,
};
use super::filter::{PublicScope, SqlParam, UsageFilter, as_u64, get_u64_col, query_filtered_rows};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RollupTier {
    Daily,
    Monthly,
}

impl RollupTier {
    const fn table(self) -> &'static str {
        match self {
            Self::Daily => "usage_daily_rollups",
            Self::Monthly => "usage_monthly_rollups",
        }
    }
}

struct RollupWhere<'a> {
    sql: String,
    params: Vec<SqlParam<'a>>,
}

#[inline]
fn push_prefix(sql: &mut String) {
    if sql.is_empty() {
        sql.push_str("WHERE ");
    } else {
        sql.push_str(" AND ");
    }
}

fn push_in_clause<'a>(
    sql: &mut String,
    params: &mut Vec<SqlParam<'a>>,
    prefix: &str,
    col: &str,
    negated: bool,
    values: &'a [String],
) {
    if values.is_empty() {
        return;
    }
    sql.push_str(prefix);
    sql.push_str(col);
    sql.push_str(if negated { " NOT IN (" } else { " IN (" });
    for (i, v) in values.iter().enumerate() {
        if i > 0 {
            sql.push_str(", ");
        }
        sql.push('?');
        params.push(SqlParam::Text(v.as_str()));
    }
    sql.push(')');
}

fn push_public_visibility<'a>(
    scope: &'a PublicScope,
    sql: &mut String,
    params: &mut Vec<SqlParam<'a>>,
) {
    let excluded = &scope.excluded_public;
    push_prefix(sql);
    sql.push_str("((r.combo_id > 0 AND r.combo_id IN (SELECT c.id FROM combos c WHERE 1=1");
    push_in_clause(sql, params, " AND ", "c.name", true, excluded);
    sql.push_str(")) OR (r.combo_id <= 0 AND r.model_row_id > 0 AND r.model_row_id IN (SELECT m.id FROM models m WHERE 1=1");
    push_in_clause(sql, params, " AND ", "m.model_id", true, excluded);
    if let Some(providers) = &scope.allowed_providers {
        if providers.is_empty() {
            sql.push_str(" AND 1=0");
        } else {
            push_in_clause(sql, params, " AND ", "m.provider_id", false, providers);
        }
    }
    if let Some(models) = &scope.allowed_models {
        if models.is_empty() {
            sql.push_str(" AND 1=0");
        } else {
            push_in_clause(sql, params, " AND ", "m.model_id", false, models);
        }
    }
    sql.push_str(")))");
}

impl<'a> RollupWhere<'a> {
    fn from_filter(f: &'a UsageFilter, tier: RollupTier) -> Self {
        let mut sql = String::new();
        let mut params: Vec<SqlParam<'a>> = Vec::new();

        if let Some(from) = f.from.as_deref() {
            push_prefix(&mut sql);
            match tier {
                RollupTier::Daily => {
                    sql.push_str("r.day_num >= CAST(strftime('%s', date(?)) AS INTEGER) / 86400");
                    params.push(SqlParam::Text(from));
                }
                RollupTier::Monthly => {
                    sql.push_str(
                        "r.month_num >= CAST(strftime('%Y', date(?)) AS INTEGER) * 100 + CAST(strftime('%m', date(?)) AS INTEGER)",
                    );
                    params.push(SqlParam::Text(from));
                    params.push(SqlParam::Text(from));
                }
            }
        }
        if let Some(to) = f.to.as_deref() {
            push_prefix(&mut sql);
            match tier {
                RollupTier::Daily => {
                    sql.push_str(
                        "r.day_num <= CAST(strftime('%s', date(datetime(?, '-1 second'))) AS INTEGER) / 86400",
                    );
                    params.push(SqlParam::Text(to));
                }
                RollupTier::Monthly => {
                    sql.push_str(
                        "r.month_num <= CAST(strftime('%Y', date(datetime(?, '-1 second'))) AS INTEGER) * 100 + CAST(strftime('%m', date(datetime(?, '-1 second'))) AS INTEGER)",
                    );
                    params.push(SqlParam::Text(to));
                    params.push(SqlParam::Text(to));
                }
            }
        }

        if let Some(scope) = &f.scope_public {
            if let Some(cid) = f.combo_id {
                push_prefix(&mut sql);
                sql.push_str("r.combo_id = ?");
                params.push(SqlParam::I64(cid.0));
            }
            if let Some(kid) = f.api_key_id {
                push_prefix(&mut sql);
                sql.push_str("r.api_key_id = ?");
                params.push(SqlParam::I64(kid.0));
            }
            if let Some(mid) = &f.model_id {
                push_prefix(&mut sql);
                sql.push_str(
                    "(r.combo_id IN (SELECT c.id FROM combos c WHERE c.name = ?) \
                     OR (r.model_row_id > 0 AND r.model_row_id IN (SELECT m.id FROM models m WHERE m.model_id = ?)))",
                );
                params.push(SqlParam::Text(mid.as_str()));
                params.push(SqlParam::Text(mid.as_str()));
            }
            push_public_visibility(scope, &mut sql, &mut params);
        } else {
            if let Some(pid) = &f.provider_id {
                push_prefix(&mut sql);
                sql.push_str(
                    "r.provider_sym = COALESCE((SELECT id FROM analytics_dim_dict WHERE kind = 1 AND val = ?), -1)",
                );
                params.push(SqlParam::Text(pid.0.as_str()));
            }
            if let Some(mid) = &f.model_id {
                push_prefix(&mut sql);
                sql.push_str(
                    "r.model_sym = COALESCE((SELECT id FROM analytics_dim_dict WHERE kind = 2 AND val = ?), -1)",
                );
                params.push(SqlParam::Text(mid.as_str()));
            }
            if let Some(aid) = f.account_id {
                push_prefix(&mut sql);
                sql.push_str("r.account_id = ?");
                params.push(SqlParam::I64(aid.0));
            }
            if let Some(cid) = f.combo_id {
                push_prefix(&mut sql);
                sql.push_str("r.combo_id = ?");
                params.push(SqlParam::I64(cid.0));
            }
            if let Some(kid) = f.api_key_id {
                push_prefix(&mut sql);
                sql.push_str("r.api_key_id = ?");
                params.push(SqlParam::I64(kid.0));
            }
            if let Some(kind) = f.key_kind {
                push_prefix(&mut sql);
                sql.push_str("r.api_key_id IN (SELECT id FROM api_keys WHERE kind = ?)");
                params.push(SqlParam::Text(kind.as_str()));
            }
            if !f.exclude_models.is_empty() {
                push_prefix(&mut sql);
                sql.push_str("r.model_sym NOT IN (SELECT id FROM analytics_dim_dict WHERE kind = 2 AND val IN (");
                for (i, v) in f.exclude_models.iter().enumerate() {
                    if i > 0 {
                        sql.push_str(", ");
                    }
                    sql.push('?');
                    params.push(SqlParam::Text(v.as_str()));
                }
                sql.push_str("))");
            }
            if !f.exclude_providers.is_empty() {
                push_prefix(&mut sql);
                sql.push_str("r.provider_sym NOT IN (SELECT id FROM analytics_dim_dict WHERE kind = 1 AND val IN (");
                for (i, v) in f.exclude_providers.iter().enumerate() {
                    if i > 0 {
                        sql.push_str(", ");
                    }
                    sql.push('?');
                    params.push(SqlParam::Text(v.as_str()));
                }
                sql.push_str("))");
            }
        }

        Self { sql, params }
    }

    fn and_clause(&self, expr: &str) -> String {
        if self.sql.is_empty() {
            format!("WHERE {expr}")
        } else {
            let bare = self.sql.strip_prefix("WHERE ").unwrap_or(&self.sql);
            format!("WHERE ({bare}) AND {expr}")
        }
    }
}

/// Fast check: if both rollup tables are empty we skip all rollup queries.
pub(crate) fn has_any_rollups(conn: &Connection) -> bool {
    let daily: bool = conn
        .query_row("SELECT EXISTS(SELECT 1 FROM usage_daily_rollups LIMIT 1)", [], |r| r.get(0))
        .unwrap_or(false);
    if daily {
        return true;
    }
    conn.query_row("SELECT EXISTS(SELECT 1 FROM usage_monthly_rollups LIMIT 1)", [], |r| r.get(0))
        .unwrap_or(false)
}

#[derive(Debug, Default)]
pub(crate) struct HotSummaryWeights {
    pub(crate) total_ms_sum: f64,
    pub(crate) total_ms_count: u64,
    pub(crate) success_connect_ms_sum: f64,
    pub(crate) success_connect_ms_count: u64,
    pub(crate) success_ttft_ms_sum: f64,
    pub(crate) success_ttft_ms_count: u64,
    pub(crate) success_total_ms_sum: f64,
    pub(crate) success_total_ms_count: u64,
    pub(crate) compression_sum: f64,
    pub(crate) compression_count: u64,
}

#[derive(Debug, Default)]
struct RollupSummaryAcc {
    unique_requests: u64,
    all_requests: u64,
    total_rows: u64,
    total_attempts: u64,
    winners: u64,
    losers: u64,
    errors: u64,
    prompt_tokens: i64,
    completion_tokens: i64,
    cached_tokens: i64,
    cost_micros: i64,
    rows_with_null_pricing: u64,
    total_ms_sum: i64,
    total_ms_count: u64,
    success_connect_ms_sum: i64,
    success_connect_ms_count: u64,
    success_ttft_ms_sum: i64,
    success_ttft_ms_count: u64,
    success_total_ms_sum: i64,
    success_total_ms_count: u64,
    compression_x100_sum: i64,
    compression_count: u64,
}

fn query_summary_tier(conn: &Connection, f: &UsageFilter, tier: RollupTier) -> Result<RollupSummaryAcc> {
    let w = RollupWhere::from_filter(f, tier);
    let sql = format!(
        "SELECT
            COALESCE(SUM(r.unique_requests), 0),
            COALESCE(SUM(r.all_requests), 0),
            COALESCE(SUM(r.total_rows), 0),
            COALESCE(SUM(r.total_attempts), 0),
            COALESCE(SUM(r.winners), 0),
            COALESCE(SUM(r.losers), 0),
            COALESCE(SUM(r.errors), 0),
            COALESCE(SUM(r.prompt_tokens), 0),
            COALESCE(SUM(r.completion_tokens), 0),
            COALESCE(SUM(r.cached_tokens), 0),
            COALESCE(SUM(r.cost_micros), 0),
            COALESCE(SUM(r.rows_with_null_pricing), 0),
            COALESCE(SUM(r.total_ms_sum), 0),
            COALESCE(SUM(r.total_ms_count), 0),
            COALESCE(SUM(r.success_connect_ms_sum), 0),
            COALESCE(SUM(r.success_connect_ms_count), 0),
            COALESCE(SUM(r.success_ttft_ms_sum), 0),
            COALESCE(SUM(r.success_ttft_ms_count), 0),
            COALESCE(SUM(r.success_total_ms_sum), 0),
            COALESCE(SUM(r.success_total_ms_count), 0),
            COALESCE(SUM(r.compression_pct_x100_sum), 0),
            COALESCE(SUM(r.compression_pct_count), 0)
         FROM {} r {}",
        tier.table(),
        w.sql
    );
    let mut stmt = conn.prepare(&sql).map_err(openproxy_db::error::map_db_error)?;
    stmt.query_row(params_from_iter(&w.params), |row| {
        Ok(RollupSummaryAcc {
            unique_requests: get_u64_col(row, 0, "unique_requests")?,
            all_requests: get_u64_col(row, 1, "all_requests")?,
            total_rows: get_u64_col(row, 2, "total_rows")?,
            total_attempts: get_u64_col(row, 3, "total_attempts")?,
            winners: get_u64_col(row, 4, "winners")?,
            losers: get_u64_col(row, 5, "losers")?,
            errors: get_u64_col(row, 6, "errors")?,
            prompt_tokens: row.get(7)?,
            completion_tokens: row.get(8)?,
            cached_tokens: row.get(9)?,
            cost_micros: row.get(10)?,
            rows_with_null_pricing: get_u64_col(row, 11, "rows_with_null_pricing")?,
            total_ms_sum: row.get(12)?,
            total_ms_count: get_u64_col(row, 13, "total_ms_count")?,
            success_connect_ms_sum: row.get(14)?,
            success_connect_ms_count: get_u64_col(row, 15, "success_connect_ms_count")?,
            success_ttft_ms_sum: row.get(16)?,
            success_ttft_ms_count: get_u64_col(row, 17, "success_ttft_ms_count")?,
            success_total_ms_sum: row.get(18)?,
            success_total_ms_count: get_u64_col(row, 19, "success_total_ms_count")?,
            compression_x100_sum: row.get(20)?,
            compression_count: get_u64_col(row, 21, "compression_pct_count")?,
        })
    })
    .map_err(openproxy_db::error::map_db_error)
}

fn weighted_opt(sum: f64, cnt: u64) -> Option<f64> {
    if cnt == 0 {
        None
    } else {
        Some(sum / cnt as f64)
    }
}

pub(crate) fn merge_summary(
    conn: &Connection,
    f: &UsageFilter,
    summary: &mut UsageSummary,
    hot: &HotSummaryWeights,
) -> Result<()> {
    if !has_any_rollups(conn) {
        return Ok(());
    }
    let d = query_summary_tier(conn, f, RollupTier::Daily)?;
    let m = query_summary_tier(conn, f, RollupTier::Monthly)?;
    if d.total_rows == 0 && m.total_rows == 0 {
        return Ok(());
    }

    summary.unique_requests += d.unique_requests + m.unique_requests;
    summary.all_requests += d.all_requests + m.all_requests;
    summary.failed_requests = summary.all_requests.saturating_sub(summary.unique_requests);
    summary.total_rows += d.total_rows + m.total_rows;
    summary.total_attempts += d.total_attempts + m.total_attempts;
    summary.winners += d.winners + m.winners;
    summary.losers += d.losers + m.losers;
    summary.errors += d.errors + m.errors;
    summary.total_prompt_tokens += d.prompt_tokens + m.prompt_tokens;
    summary.total_completion_tokens += d.completion_tokens + m.completion_tokens;
    summary.total_cached_tokens += d.cached_tokens + m.cached_tokens;
    summary.total_cost_usd += (d.cost_micros + m.cost_micros) as f64 / 1_000_000.0;
    summary.rows_with_null_pricing += d.rows_with_null_pricing + m.rows_with_null_pricing;

    let total_ms_cnt = hot.total_ms_count + d.total_ms_count + m.total_ms_count;
    summary.avg_total_ms = if total_ms_cnt == 0 {
        0.0
    } else {
        (hot.total_ms_sum + (d.total_ms_sum + m.total_ms_sum) as f64) / total_ms_cnt as f64
    };
    summary.avg_success_connect_ms = weighted_opt(
        hot.success_connect_ms_sum + (d.success_connect_ms_sum + m.success_connect_ms_sum) as f64,
        hot.success_connect_ms_count + d.success_connect_ms_count + m.success_connect_ms_count,
    );
    let ttft = weighted_opt(
        hot.success_ttft_ms_sum + (d.success_ttft_ms_sum + m.success_ttft_ms_sum) as f64,
        hot.success_ttft_ms_count + d.success_ttft_ms_count + m.success_ttft_ms_count,
    );
    summary.avg_ttft_ms = ttft;
    summary.avg_success_ttft_ms = ttft;
    summary.avg_success_total_ms = weighted_opt(
        hot.success_total_ms_sum + (d.success_total_ms_sum + m.success_total_ms_sum) as f64,
        hot.success_total_ms_count + d.success_total_ms_count + m.success_total_ms_count,
    );
    summary.avg_compression_savings_pct = weighted_opt(
        hot.compression_sum + (d.compression_x100_sum + m.compression_x100_sum) as f64 / 100.0,
        hot.compression_count + d.compression_count + m.compression_count,
    );
    Ok(())
}

pub(crate) fn merge_by_model(
    conn: &Connection,
    f: &UsageFilter,
    hot: Vec<ByModelRow>,
) -> Result<Vec<ByModelRow>> {
    if !has_any_rollups(conn) {
        return Ok(hot);
    }
    let mut map: HashMap<(String, String), (ByModelRow, f64, u64)> = HashMap::new();
    for row in hot {
        let comp_cnt = if row.avg_compression_savings_pct.is_some() { row.unique_requests.max(1) } else { 0 };
        let comp_sum = row.avg_compression_savings_pct.unwrap_or(0.0) * comp_cnt as f64;
        map.insert((row.provider_id.0.clone(), row.upstream_model_id.clone()), (row, comp_sum, comp_cnt));
    }
    for tier in [RollupTier::Daily, RollupTier::Monthly] {
        let w = RollupWhere::from_filter(f, tier);
        let sql = if f.scope_public.is_some() {
            format!(
                "SELECT
                    CASE WHEN r.combo_id > 0 THEN '' ELSE COALESCE(m.provider_id, '') END AS pid,
                    COALESCE(c.name, m.model_id) AS mid,
                    SUM(r.unique_requests), SUM(r.total_rows), SUM(r.winners),
                    SUM(r.prompt_tokens), SUM(r.completion_tokens), SUM(r.cached_tokens),
                    SUM(r.cost_micros), SUM(r.compression_pct_x100_sum), SUM(r.compression_pct_count)
                 FROM {} r
                 LEFT JOIN combos c ON c.id = r.combo_id AND r.combo_id > 0
                 LEFT JOIN models m ON m.id = r.model_row_id AND r.model_row_id > 0
                 {} GROUP BY 1, 2",
                tier.table(),
                w.sql
            )
        } else {
            format!(
                "SELECT
                    dp.val, dm.val,
                    SUM(r.unique_requests), SUM(r.total_rows), SUM(r.winners),
                    SUM(r.prompt_tokens), SUM(r.completion_tokens), SUM(r.cached_tokens),
                    SUM(r.cost_micros), SUM(r.compression_pct_x100_sum), SUM(r.compression_pct_count)
                 FROM {} r
                 JOIN analytics_dim_dict dp ON dp.id = r.provider_sym
                 JOIN analytics_dim_dict dm ON dm.id = r.model_sym
                 {} GROUP BY dp.val, dm.val",
                tier.table(),
                w.sql
            )
        };
        let rows = query_filtered_rows(conn, &sql, &w.params, "rollup_by_model", |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                get_u64_col(r, 2, "unique_requests")?,
                get_u64_col(r, 3, "total_rows")?,
                get_u64_col(r, 4, "winners")?,
                r.get::<_, i64>(5)?,
                r.get::<_, i64>(6)?,
                r.get::<_, i64>(7)?,
                r.get::<_, i64>(8)?,
                r.get::<_, i64>(9)?,
                get_u64_col(r, 10, "compression_pct_count")?,
            ))
        })?;
        for (pid, mid, uq, tr, win, pt, ct, cat, cm, cx100, ccnt) in rows {
            let entry = map.entry((pid.clone(), mid.clone())).or_insert_with(|| {
                (
                    ByModelRow {
                        provider_id: ProviderId::new(pid),
                        upstream_model_id: mid,
                        unique_requests: 0,
                        total_rows: 0,
                        winners: 0,
                        total_prompt_tokens: 0,
                        total_completion_tokens: 0,
                        total_cached_tokens: 0,
                        total_cost_usd: 0.0,
                        avg_compression_savings_pct: None,
                    },
                    0.0,
                    0,
                )
            });
            entry.0.unique_requests += uq;
            entry.0.total_rows += tr;
            entry.0.winners += win;
            entry.0.total_prompt_tokens += pt;
            entry.0.total_completion_tokens += ct;
            entry.0.total_cached_tokens += cat;
            entry.0.total_cost_usd += cm as f64 / 1_000_000.0;
            entry.1 += cx100 as f64 / 100.0;
            entry.2 += ccnt;
        }
    }
    let mut out: Vec<ByModelRow> = map
        .into_values()
        .map(|(mut r, csum, ccnt)| {
            if ccnt > 0 {
                r.avg_compression_savings_pct = Some(csum / ccnt as f64);
            }
            r
        })
        .collect();
    out.sort_by(|a, b| {
        b.total_cost_usd
            .total_cmp(&a.total_cost_usd)
            .then_with(|| a.provider_id.0.cmp(&b.provider_id.0))
            .then_with(|| a.upstream_model_id.cmp(&b.upstream_model_id))
    });
    Ok(out)
}

pub(crate) fn merge_by_provider(
    conn: &Connection,
    f: &UsageFilter,
    hot: Vec<ByProviderRow>,
) -> Result<Vec<ByProviderRow>> {
    if !has_any_rollups(conn) {
        return Ok(hot);
    }
    let mut map: HashMap<String, (ByProviderRow, f64, u64)> = HashMap::new();
    for row in hot {
        let comp_cnt = if row.avg_compression_savings_pct.is_some() { row.unique_requests.max(1) } else { 0 };
        let comp_sum = row.avg_compression_savings_pct.unwrap_or(0.0) * comp_cnt as f64;
        map.insert(row.provider_id.clone(), (row, comp_sum, comp_cnt));
    }
    for tier in [RollupTier::Daily, RollupTier::Monthly] {
        let w = RollupWhere::from_filter(f, tier);
        let sql = if f.scope_public.is_some() {
            format!(
                "SELECT
                    COALESCE(c.name, m.model_id) AS pid,
                    SUM(r.unique_requests), SUM(r.total_rows), SUM(r.winners),
                    SUM(r.prompt_tokens), SUM(r.completion_tokens), SUM(r.cached_tokens),
                    SUM(r.cost_micros), SUM(r.compression_pct_x100_sum), SUM(r.compression_pct_count)
                 FROM {} r
                 LEFT JOIN combos c ON c.id = r.combo_id AND r.combo_id > 0
                 LEFT JOIN models m ON m.id = r.model_row_id AND r.model_row_id > 0
                 {} GROUP BY 1",
                tier.table(),
                w.sql
            )
        } else {
            format!(
                "SELECT
                    dp.val,
                    SUM(r.unique_requests), SUM(r.total_rows), SUM(r.winners),
                    SUM(r.prompt_tokens), SUM(r.completion_tokens), SUM(r.cached_tokens),
                    SUM(r.cost_micros), SUM(r.compression_pct_x100_sum), SUM(r.compression_pct_count)
                 FROM {} r
                 JOIN analytics_dim_dict dp ON dp.id = r.provider_sym
                 {} GROUP BY dp.val",
                tier.table(),
                w.sql
            )
        };
        let rows = query_filtered_rows(conn, &sql, &w.params, "rollup_by_provider", |r| {
            Ok((
                r.get::<_, String>(0)?,
                get_u64_col(r, 1, "unique_requests")?,
                get_u64_col(r, 2, "total_rows")?,
                get_u64_col(r, 3, "winners")?,
                get_u64_col(r, 4, "prompt_tokens")?,
                get_u64_col(r, 5, "completion_tokens")?,
                get_u64_col(r, 6, "cached_tokens")?,
                r.get::<_, i64>(7)?,
                r.get::<_, i64>(8)?,
                get_u64_col(r, 9, "compression_pct_count")?,
            ))
        })?;
        for (pid, uq, tr, win, pt, ct, cat, cm, cx100, ccnt) in rows {
            let entry = map.entry(pid.clone()).or_insert_with(|| {
                (
                    ByProviderRow {
                        provider_id: pid,
                        unique_requests: 0,
                        total_rows: 0,
                        winners: 0,
                        total_prompt_tokens: 0,
                        total_completion_tokens: 0,
                        total_cached_tokens: 0,
                        total_cost_usd: 0.0,
                        avg_compression_savings_pct: None,
                    },
                    0.0,
                    0,
                )
            });
            entry.0.unique_requests += uq;
            entry.0.total_rows += tr;
            entry.0.winners += win;
            entry.0.total_prompt_tokens += pt;
            entry.0.total_completion_tokens += ct;
            entry.0.total_cached_tokens += cat;
            entry.0.total_cost_usd += cm as f64 / 1_000_000.0;
            entry.1 += cx100 as f64 / 100.0;
            entry.2 += ccnt;
        }
    }
    let mut out: Vec<ByProviderRow> = map
        .into_values()
        .map(|(mut r, csum, ccnt)| {
            if ccnt > 0 {
                r.avg_compression_savings_pct = Some(csum / ccnt as f64);
            }
            r
        })
        .collect();
    out.sort_by(|a, b| {
        b.total_cost_usd
            .total_cmp(&a.total_cost_usd)
            .then_with(|| a.provider_id.cmp(&b.provider_id))
    });
    Ok(out)
}

pub(crate) fn merge_monthly_by_provider(
    conn: &Connection,
    f: &UsageFilter,
    hot: Vec<MonthlyByProviderRow>,
) -> Result<Vec<MonthlyByProviderRow>> {
    if !has_any_rollups(conn) {
        return Ok(hot);
    }
    let mut map: HashMap<(String, String), MonthlyByProviderRow> = HashMap::new();
    for row in hot {
        map.insert((row.provider_id.clone(), row.month.clone()), row);
    }
    for tier in [RollupTier::Daily, RollupTier::Monthly] {
        let w = RollupWhere::from_filter(f, tier);
        let month_expr = match tier {
            RollupTier::Daily => "strftime('%Y-%m', r.day_num * 86400, 'unixepoch')",
            RollupTier::Monthly => "printf('%04d-%02d', r.month_num / 100, r.month_num % 100)",
        };
        let sql = if f.scope_public.is_some() {
            format!(
                "SELECT
                    COALESCE(c.name, m.model_id) AS pid,
                    {month_expr} AS month,
                    SUM(r.unique_requests), SUM(r.total_rows),
                    SUM(r.prompt_tokens), SUM(r.completion_tokens), SUM(r.cost_micros)
                 FROM {} r
                 LEFT JOIN combos c ON c.id = r.combo_id AND r.combo_id > 0
                 LEFT JOIN models m ON m.id = r.model_row_id AND r.model_row_id > 0
                 {} GROUP BY 1, 2",
                tier.table(),
                w.sql
            )
        } else {
            format!(
                "SELECT
                    dp.val,
                    {month_expr} AS month,
                    SUM(r.unique_requests), SUM(r.total_rows),
                    SUM(r.prompt_tokens), SUM(r.completion_tokens), SUM(r.cost_micros)
                 FROM {} r
                 JOIN analytics_dim_dict dp ON dp.id = r.provider_sym
                 {} GROUP BY dp.val, month",
                tier.table(),
                w.sql
            )
        };
        let rows = query_filtered_rows(conn, &sql, &w.params, "rollup_monthly_by_provider", |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                get_u64_col(r, 2, "unique_requests")?,
                get_u64_col(r, 3, "total_rows")?,
                get_u64_col(r, 4, "prompt_tokens")?,
                get_u64_col(r, 5, "completion_tokens")?,
                r.get::<_, i64>(6)?,
            ))
        })?;
        for (pid, month, uq, tr, pt, ct, cm) in rows {
            let entry = map.entry((pid.clone(), month.clone())).or_insert_with(|| MonthlyByProviderRow {
                provider_id: pid,
                month,
                unique_requests: 0,
                total_rows: 0,
                total_prompt_tokens: 0,
                total_completion_tokens: 0,
                total_cost_usd: 0.0,
            });
            entry.unique_requests += uq;
            entry.total_rows += tr;
            entry.total_prompt_tokens += pt;
            entry.total_completion_tokens += ct;
            entry.total_cost_usd += cm as f64 / 1_000_000.0;
        }
    }
    let mut out: Vec<MonthlyByProviderRow> = map.into_values().collect();
    out.sort_by(|a, b| {
        a.month
            .cmp(&b.month)
            .then_with(|| b.total_cost_usd.total_cmp(&a.total_cost_usd))
            .then_with(|| a.provider_id.cmp(&b.provider_id))
    });
    Ok(out)
}

pub(crate) fn merge_by_day(
    conn: &Connection,
    f: &UsageFilter,
    hot: Vec<ByDayRow>,
) -> Result<Vec<ByDayRow>> {
    if !has_any_rollups(conn) {
        return Ok(hot);
    }
    let mut map: HashMap<String, ByDayRow> = HashMap::new();
    for row in hot {
        map.insert(row.date.clone(), row);
    }
    for tier in [RollupTier::Daily, RollupTier::Monthly] {
        let w = RollupWhere::from_filter(f, tier);
        let date_expr = match tier {
            RollupTier::Daily => "date(r.day_num * 86400, 'unixepoch')",
            RollupTier::Monthly => "printf('%04d-%02d-01', r.month_num / 100, r.month_num % 100)",
        };
        let sql = format!(
            "SELECT
                {date_expr} AS d,
                SUM(r.unique_requests), SUM(r.total_rows),
                SUM(r.prompt_tokens), SUM(r.completion_tokens),
                SUM(r.cost_micros), SUM(r.errors)
             FROM {} r {}
             GROUP BY d",
            tier.table(),
            w.sql
        );
        let rows = query_filtered_rows(conn, &sql, &w.params, "rollup_by_day", |r| {
            Ok((
                r.get::<_, String>(0)?,
                get_u64_col(r, 1, "unique_requests")?,
                get_u64_col(r, 2, "total_rows")?,
                get_u64_col(r, 3, "prompt_tokens")?,
                get_u64_col(r, 4, "completion_tokens")?,
                r.get::<_, i64>(5)?,
                as_u64(r.get::<_, i64>(6)?, "errors")?,
            ))
        })?;
        for (date, uq, tr, pt, ct, cm, errs) in rows {
            let entry = map.entry(date.clone()).or_insert_with(|| ByDayRow {
                date,
                unique_requests: 0,
                total_rows: 0,
                total_prompt_tokens: 0,
                total_completion_tokens: 0,
                total_cost_usd: 0.0,
                errors: 0,
            });
            entry.unique_requests += uq;
            entry.total_rows += tr;
            entry.total_prompt_tokens += pt;
            entry.total_completion_tokens += ct;
            entry.total_cost_usd += cm as f64 / 1_000_000.0;
            entry.errors += errs;
        }
    }
    let mut out: Vec<ByDayRow> = map.into_values().collect();
    out.sort_by(|a, b| a.date.cmp(&b.date));
    Ok(out)
}

pub(crate) fn merge_by_account(
    conn: &Connection,
    f: &UsageFilter,
    hot: Vec<ByAccountRow>,
) -> Result<Vec<ByAccountRow>> {
    if !has_any_rollups(conn) {
        return Ok(hot);
    }
    let mut map: HashMap<(i64, String), ByAccountRow> = HashMap::new();
    for row in hot {
        map.insert((row.account_id.0, row.provider_id.0.clone()), row);
    }
    for tier in [RollupTier::Daily, RollupTier::Monthly] {
        let w = RollupWhere::from_filter(f, tier);
        let where_clause = w.and_clause("r.account_id > 0");
        let sql = format!(
            "SELECT
                r.account_id, dp.val,
                SUM(r.unique_requests), SUM(r.total_rows),
                SUM(r.errors), SUM(r.cost_micros)
             FROM {} r
             JOIN analytics_dim_dict dp ON dp.id = r.provider_sym
             {where_clause}
             GROUP BY r.account_id, dp.val",
            tier.table()
        );
        let rows = query_filtered_rows(conn, &sql, &w.params, "rollup_by_account", |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                get_u64_col(r, 2, "unique_requests")?,
                get_u64_col(r, 3, "total_rows")?,
                as_u64(r.get::<_, i64>(4)?, "errors")?,
                r.get::<_, i64>(5)?,
            ))
        })?;
        for (aid, pid, uq, tr, errs, cm) in rows {
            let entry = map.entry((aid, pid.clone())).or_insert_with(|| ByAccountRow {
                account_id: AccountId(aid),
                provider_id: ProviderId::new(pid),
                unique_requests: 0,
                total_rows: 0,
                errors: 0,
                total_cost_usd: 0.0,
            });
            entry.unique_requests += uq;
            entry.total_rows += tr;
            entry.errors += errs;
            entry.total_cost_usd += cm as f64 / 1_000_000.0;
        }
    }
    let mut out: Vec<ByAccountRow> = map.into_values().collect();
    out.sort_by(|a, b| {
        b.total_cost_usd
            .total_cmp(&a.total_cost_usd)
            .then_with(|| a.account_id.0.cmp(&b.account_id.0))
    });
    Ok(out)
}

pub(crate) fn merge_by_combo(
    conn: &Connection,
    f: &UsageFilter,
    hot: Vec<ByComboRow>,
) -> Result<Vec<ByComboRow>> {
    if !has_any_rollups(conn) {
        return Ok(hot);
    }
    let mut map: HashMap<i64, ByComboRow> = HashMap::new();
    for row in hot {
        map.insert(row.combo_id, row);
    }
    for tier in [RollupTier::Daily, RollupTier::Monthly] {
        let w = RollupWhere::from_filter(f, tier);
        let where_clause = w.and_clause("r.combo_id > 0");
        let sql = format!(
            "SELECT
                r.combo_id, COALESCE(c.name, ''),
                SUM(r.all_requests), SUM(r.unique_requests), SUM(r.total_rows)
             FROM {} r
             LEFT JOIN combos c ON c.id = r.combo_id
             {where_clause}
             GROUP BY r.combo_id, c.name",
            tier.table()
        );
        let rows = query_filtered_rows(conn, &sql, &w.params, "rollup_by_combo", |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                get_u64_col(r, 2, "all_requests")?,
                get_u64_col(r, 3, "unique_requests")?,
                get_u64_col(r, 4, "total_rows")?,
            ))
        })?;
        for (cid, cname, all_req, ok_req, attempts) in rows {
            let entry = map.entry(cid).or_insert_with(|| ByComboRow {
                combo_id: cid,
                combo_name: cname,
                requests: 0,
                ok_requests: 0,
                error_requests: 0,
                total_attempts: 0,
                success_rate_pct: 0.0,
                error_rate_pct: 0.0,
                avg_attempts: 0.0,
                avg_ok_ms: None,
                avg_error_ms: None,
            });
            entry.requests += all_req;
            entry.ok_requests += ok_req;
            entry.error_requests = entry.requests.saturating_sub(entry.ok_requests);
            entry.total_attempts += attempts;
            if entry.requests > 0 {
                let req_f = entry.requests as f64;
                entry.success_rate_pct = (100.0 * entry.ok_requests as f64 / req_f * 100.0).round() / 100.0;
                entry.error_rate_pct = (100.0 * entry.error_requests as f64 / req_f * 100.0).round() / 100.0;
                entry.avg_attempts = (entry.total_attempts as f64 / req_f * 100.0).round() / 100.0;
            }
        }
    }
    let mut out: Vec<ByComboRow> = map.into_values().collect();
    out.sort_by(|a, b| b.requests.cmp(&a.requests).then_with(|| a.combo_id.cmp(&b.combo_id)));
    Ok(out)
}

#[cfg(test)]
#[path = "../../../tests/unit/usage__analytics__rollups.rs"]
mod tests;
