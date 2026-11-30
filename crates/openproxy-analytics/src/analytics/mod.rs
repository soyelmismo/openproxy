//! Latency percentiles (t-digest) and race statistics, backing
//! `/admin/usage/latency` and `/admin/usage/races`. Spec: docs/mvp-spec.md §7.
//!
//! [`latency_percentiles`] streams the latency columns of race winners
//! (`race_lost = 0`) into per-metric t-digests and returns p50/p95.
//! [`race_stats`] streams rows with `race_total > 1` and aggregates totals,
//! average winner position and per-target wins in Rust.

#[cfg(test)]
#[path = "../../tests/unit/analytics__tests/mod.rs"]
mod tests;

use crate::error::{CoreError, Result};
use crate::usage::UsageFilter;
use crate::usage::analytics::filter::BuiltWhere;
use rusqlite::{Connection, params_from_iter};
use serde::{Deserialize, Serialize};
use tdigest::TDigest;

/// Centroids per t-digest. Spec §7 prescribes 200.
const TDIGEST_CENTROIDS: usize = 200;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LatencyPercentiles {
    pub samples: u64,
    pub p50_connect_ms: Option<f64>,
    pub p95_connect_ms: Option<f64>,
    pub p50_ttft_ms: Option<f64>,
    pub p95_ttft_ms: Option<f64>,
    pub p50_total_ms: Option<f64>,
    pub p95_total_ms: Option<f64>,
    pub p50_tokens_per_sec: Option<f64>,
    pub p95_tokens_per_sec: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RaceStats {
    /// `COUNT(DISTINCT request_id)` over rows with `race_total > 1`.
    pub total_races: u64,
    /// `COUNT(*)` of winners (`race_lost = 0`). Equals `total_races` when every
    /// race produced exactly one winner; diverges when a race ends with no
    /// winner or several.
    pub winners: u64,
    /// `COUNT(*)` of losers (`race_lost = 1`).
    pub losers: u64,
    /// Average `priority_order` of the winning target. `None` when no winner has
    /// a resolvable `combo_target_id`. `1.0` means the first target always wins.
    pub avg_winner_position: Option<f64>,
    /// Always `None`: the spec reserves it for the winner's `ttft` minus the first
    /// target's `ttft`, and that per-target first-byte data is not persisted yet.
    pub avg_ttft_savings_ms: Option<f64>,
    /// `(combo_target_id, win_count)` ordered by `win_count` DESC, then
    /// `combo_target_id` ASC for stable output.
    pub wins_by_target: Vec<(i64, u64)>,
}

/// Thin wrapper over [`TDigest`]'s built-in reusable buffer (`push` / `flush`),
/// which sorts in-place via `sort_unstable_by(f64::total_cmp)` and reuses the
/// same backing `Vec<f64>` across batches without re-allocating.
struct StreamingDigest {
    digest: TDigest,
    count: u64,
}

impl StreamingDigest {
    fn new() -> Self {
        Self {
            digest: TDigest::new_with_size(TDIGEST_CENTROIDS),
            count: 0,
        }
    }

    fn push(&mut self, value: f64) {
        if !value.is_finite() {
            return;
        }
        self.count += 1;
        self.digest.push(value);
    }

    fn quantile(&mut self, q: f64) -> Option<f64> {
        if self.count == 0 {
            return None;
        }
        self.digest.flush();
        self.digest.estimate_quantile(q)
    }
}

pub fn latency_percentiles(conn: &Connection, f: &UsageFilter) -> Result<LatencyPercentiles> {
    let w = BuiltWhere::from_filter(f);
    let where_clause = w.and_clause(
        "race_lost = 0 AND status_code >= 200 AND status_code < 400          AND (error_msg IS NULL OR error_msg != 'predict_skipped')",
    );

    let sql = format!(
        "SELECT connect_ms, ttft_ms, total_ms, tokens_per_sec \
         FROM usage {where_clause}"
    );

    let mut stmt = conn
        .prepare(&sql)
        .map_err(openproxy_db::error::map_db_error)?;

    let mut connect = StreamingDigest::new();
    let mut ttft = StreamingDigest::new();
    let mut total = StreamingDigest::new();
    let mut tps = StreamingDigest::new();
    let mut rows_seen: u64 = 0;

    let mut rows = stmt
        .query(params_from_iter(&w.params))
        .map_err(openproxy_db::error::map_db_error)?;

    while let Some(row) = rows.next().map_err(openproxy_db::error::map_db_error)? {
        rows_seen += 1;
        if let Some(v) = row
            .get::<_, Option<i64>>(0)
            .map_err(|e| map_row_err(e, "connect_ms"))?
        {
            connect.push(v as f64);
        }
        if let Some(v) = row
            .get::<_, Option<i64>>(1)
            .map_err(|e| map_row_err(e, "ttft_ms"))?
        {
            ttft.push(v as f64);
        }
        if let Some(v) = row
            .get::<_, Option<i64>>(2)
            .map_err(|e| map_row_err(e, "total_ms"))?
        {
            total.push(v as f64);
        }
        if let Some(v) = row
            .get::<_, Option<f64>>(3)
            .map_err(|e| map_row_err(e, "tokens_per_sec"))?
        {
            tps.push(v);
        }
    }

    Ok(LatencyPercentiles {
        samples: rows_seen,
        p50_connect_ms: connect.quantile(0.50),
        p95_connect_ms: connect.quantile(0.95),
        p50_ttft_ms: ttft.quantile(0.50),
        p95_ttft_ms: ttft.quantile(0.95),
        p50_total_ms: total.quantile(0.50),
        p95_total_ms: total.quantile(0.95),
        p50_tokens_per_sec: tps.quantile(0.50),
        p95_tokens_per_sec: tps.quantile(0.95),
    })
}

fn map_row_err(e: rusqlite::Error, column: &'static str) -> CoreError {
    CoreError::Database {
        message: format!("read latency_percentiles column {column}: {e}"),
        source: Some(std::sync::Arc::new(e)),
    }
}

fn build_race_where_clause(where_sql: &str) -> String {
    if where_sql.is_empty() {
        return "WHERE usage.race_total > 1".to_owned();
    }

    let bare = where_sql.strip_prefix("WHERE ").unwrap_or(where_sql);
    let mut out = String::with_capacity(bare.len() + 64);
    out.push_str("WHERE (");

    let bytes = bare.as_bytes();
    let mut i = 0;
    let mut last_copied = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let preceded_by_dot = start > 0 && bytes[start - 1] == b'.';
            if !preceded_by_dot {
                let ident = &bare[start..i];
                if matches!(
                    ident,
                    "created_at"
                        | "model_row_id"
                        | "provider_id"
                        | "upstream_model_id"
                        | "account_id"
                        | "combo_id"
                        | "api_key_id"
                        | "race_total"
                        | "race_lost"
                ) {
                    out.push_str(&bare[last_copied..start]);
                    out.push_str("usage.");
                    last_copied = start;
                }
            }
        } else {
            i += 1;
        }
    }
    out.push_str(&bare[last_copied..]);
    out.push_str(") AND usage.race_total > 1");
    out
}

pub fn race_stats(conn: &Connection, f: &UsageFilter) -> Result<RaceStats> {
    let w = BuiltWhere::from_filter(f);
    let where_clause = build_race_where_clause(&w.sql);

    let summary_sql = format!(
        "SELECT \
             COUNT(DISTINCT usage.request_id), \
             COALESCE(SUM(CASE WHEN usage.race_lost = 0 THEN 1 ELSE 0 END), 0), \
             COALESCE(SUM(CASE WHEN usage.race_lost != 0 THEN 1 ELSE 0 END), 0), \
             AVG(CASE WHEN usage.race_lost = 0 AND usage.combo_target_id IS NOT NULL THEN ct.priority_order END) \
         FROM usage \
         LEFT JOIN combo_targets AS ct ON ct.id = usage.combo_target_id \
         {where_clause}"
    );

    let (total_races, winners, losers, avg_winner_position): (u64, u64, u64, Option<f64>) = conn
        .prepare(&summary_sql)
        .map_err(openproxy_db::error::map_db_error)?
        .query_row(params_from_iter(&w.params), |row| {
            let total: i64 = row.get(0)?;
            let winners: i64 = row.get(1)?;
            let losers: i64 = row.get(2)?;
            let avg_pos: Option<f64> = row.get(3)?;
            Ok((
                total.max(0) as u64,
                winners.max(0) as u64,
                losers.max(0) as u64,
                avg_pos,
            ))
        })
        .map_err(openproxy_db::error::map_db_error)?;

    let targets_sql = format!(
        "SELECT usage.combo_target_id, COUNT(*) AS wins \
         FROM usage \
         {where_clause} AND usage.race_lost = 0 AND usage.combo_target_id IS NOT NULL \
         GROUP BY usage.combo_target_id \
         ORDER BY wins DESC, usage.combo_target_id ASC"
    );

    let mut targets_stmt = conn
        .prepare(&targets_sql)
        .map_err(openproxy_db::error::map_db_error)?;
    let target_rows = targets_stmt
        .query_map(params_from_iter(&w.params), |row| {
            let target_id: i64 = row.get(0)?;
            let wins: i64 = row.get(1)?;
            Ok((target_id, wins.max(0) as u64))
        })
        .map_err(openproxy_db::error::map_db_error)?;

    let mut wins_by_target = Vec::new();
    for r in target_rows {
        wins_by_target.push(r.map_err(openproxy_db::error::map_db_error)?);
    }

    Ok(RaceStats {
        total_races,
        winners,
        losers,
        avg_winner_position,
        avg_ttft_savings_ms: None,
        wins_by_target,
    })
}
