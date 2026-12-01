//! DB loaders of the latency predictor: recent successful samples per
//! (provider, model_row) level and recorded timeout cuts for the
//! anti-starvation relax. Pure queries; the cache in `super` calls these
//! from `load_sync` and from the background refresh.

use rusqlite::Connection;

use super::BudgetKey;
use super::stats::Sample;

/// How many recent successful rows per target feed the snapshot.
pub(super) const SAMPLE_LIMIT: i64 = 400;
/// History window for successes and cuts alike.
pub(super) const HISTORY_WINDOW_DAYS: i64 = 7;

/// Session history window: only the last ten minutes of that session feed
/// it, so a cache that expired six minutes ago stops paying for the warm
/// regime it had before.
pub(super) const SESSION_WINDOW_MINUTES: i64 = 10;

/// Cut rows (`headers`/`idle_chunk` timeouts) considered for the relax.
pub(super) const CENSORED_LIMIT: i64 = 100;

const SQL_SUCCESS_GLOBAL: &str = "SELECT ttft_ms, max_chunk_gap_ms, prompt_tokens, prompt_tokens_estimated,             (julianday('now') - julianday(created_at)) * 24.0      FROM usage      WHERE provider_id = ?1 AND model_row_id = ?2        AND created_at >= datetime('now', ?3)        AND status_code >= 200 AND status_code < 400        AND (ttft_ms > 0 OR max_chunk_gap_ms > 0)      ORDER BY created_at DESC LIMIT ?4";

const SQL_SUCCESS_SESSION: &str = "SELECT ttft_ms, max_chunk_gap_ms, prompt_tokens, prompt_tokens_estimated,             (julianday('now') - julianday(created_at)) * 24.0      FROM usage      WHERE provider_id = ?1 AND model_row_id = ?2        AND created_at >= datetime('now', ?3)        AND status_code >= 200 AND status_code < 400        AND (ttft_ms > 0 OR max_chunk_gap_ms > 0)        AND session_hash = ?5      ORDER BY created_at DESC LIMIT ?4";

const SQL_CENSORED_GLOBAL: &str = "SELECT error_msg FROM (         SELECT error_msg FROM usage          WHERE provider_id = ?1 AND model_row_id = ?2            AND created_at >= datetime('now', ?3)            AND error_msg IS NOT NULL          ORDER BY created_at DESC LIMIT ?4     ) WHERE error_msg LIKE '%in phase % after %ms%'";

const SQL_CENSORED_SESSION: &str = "SELECT error_msg FROM (         SELECT error_msg FROM usage          WHERE provider_id = ?1 AND model_row_id = ?2            AND created_at >= datetime('now', ?3)            AND error_msg IS NOT NULL            AND session_hash = ?5          ORDER BY created_at DESC LIMIT ?4     ) WHERE error_msg LIKE '%in phase % after %ms%'";

const TTFT_PHASE_MARKERS: &[&str] = &["in phase ttft after ", "in phase headers after "];
const CHUNK_PHASE_MARKERS: &[&str] = &["in phase idle_chunk after "];

struct CombinedSampleRow {
    ttft_ms: Option<f64>,
    gap_ms: Option<f64>,
    prompt_tokens: u64,
    estimated: bool,
    age_hours: f64,
}

fn map_combined_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<CombinedSampleRow> {
    Ok(CombinedSampleRow {
        ttft_ms: row.get::<_, Option<f64>>(0)?,
        gap_ms: row.get::<_, Option<f64>>(1)?,
        prompt_tokens: row.get::<_, Option<i64>>(2)?.unwrap_or(0).max(0) as u64,
        estimated: row.get::<_, Option<i64>>(3)?.unwrap_or(0) != 0,
        age_hours: row.get::<_, Option<f64>>(4)?.unwrap_or(0.0).max(0.0),
    })
}

/// Pulls recent successful TTFT and inter-chunk gap samples in one cached SQLite
/// query aligned to `idx_usage_provider_model_row_created`.
pub(super) fn load_success_and_gap_rows(
    conn: &Connection,
    key: &BudgetKey,
) -> Option<(Vec<Sample>, Vec<Sample>)> {
    let mut ttft_samples = Vec::new();
    let mut gap_samples = Vec::new();

    let mut push_row = |row: CombinedSampleRow| {
        if let Some(v) = row.ttft_ms
            && v > 0.0
        {
            ttft_samples.push(Sample {
                value_ms: (v as u64).max(1),
                prompt_tokens: row.prompt_tokens,
                estimated: row.estimated,
                age_hours: row.age_hours,
            });
        }
        if let Some(g) = row.gap_ms
            && g > 0.0
        {
            gap_samples.push(Sample {
                value_ms: (g as u64).max(1),
                prompt_tokens: row.prompt_tokens,
                estimated: row.estimated,
                age_hours: row.age_hours,
            });
        }
    };

    match key.session_hash {
        Some(hash) => {
            let window = format!("-{SESSION_WINDOW_MINUTES} minutes");
            let mut stmt = conn.prepare_cached(SQL_SUCCESS_SESSION).ok()?;
            let rows = stmt
                .query_map(
                    rusqlite::params![
                        key.provider.as_ref(),
                        key.model_row_id,
                        window,
                        SAMPLE_LIMIT,
                        hash as i64
                    ],
                    map_combined_row,
                )
                .ok()?;
            for r in rows.flatten() {
                push_row(r);
            }
        }
        None => {
            let window = format!("-{HISTORY_WINDOW_DAYS} days");
            let mut stmt = conn.prepare_cached(SQL_SUCCESS_GLOBAL).ok()?;
            let rows = stmt
                .query_map(
                    rusqlite::params![
                        key.provider.as_ref(),
                        key.model_row_id,
                        window,
                        SAMPLE_LIMIT
                    ],
                    map_combined_row,
                )
                .ok()?;
            for r in rows.flatten() {
                push_row(r);
            }
        }
    }

    (!ttft_samples.is_empty()).then_some((ttft_samples, gap_samples))
}

/// Loads both largest `ttft`/`headers`-phase timeout and largest `idle_chunk`-phase
/// timeout in a single cached SQLite query.
pub(super) fn load_censored_max_both(conn: &Connection, key: &BudgetKey) -> (u64, u64) {
    let mut ttft_max = 0u64;
    let mut chunk_max = 0u64;

    let mut fold_msg = |msg: &str| {
        if let Some(ms) = parse_phase_timeout_ms(msg, TTFT_PHASE_MARKERS) {
            ttft_max = ttft_max.max(ms);
        } else if let Some(ms) = parse_phase_timeout_ms(msg, CHUNK_PHASE_MARKERS) {
            chunk_max = chunk_max.max(ms);
        }
    };

    match key.session_hash {
        Some(hash) => {
            let window = format!("-{SESSION_WINDOW_MINUTES} minutes");
            let Ok(mut stmt) = conn.prepare_cached(SQL_CENSORED_SESSION) else {
                return (0, 0);
            };
            let Ok(rows) = stmt.query_map(
                rusqlite::params![
                    key.provider.as_ref(),
                    key.model_row_id,
                    window,
                    CENSORED_LIMIT,
                    hash as i64
                ],
                |r| r.get::<_, Option<String>>(0),
            ) else {
                return (0, 0);
            };
            for msg in rows.flatten().flatten() {
                fold_msg(&msg);
            }
        }
        None => {
            let window = format!("-{HISTORY_WINDOW_DAYS} days");
            let Ok(mut stmt) = conn.prepare_cached(SQL_CENSORED_GLOBAL) else {
                return (0, 0);
            };
            let Ok(rows) = stmt.query_map(
                rusqlite::params![
                    key.provider.as_ref(),
                    key.model_row_id,
                    window,
                    CENSORED_LIMIT
                ],
                |r| r.get::<_, Option<String>>(0),
            ) else {
                return (0, 0);
            };
            for msg in rows.flatten().flatten() {
                fold_msg(&msg);
            }
        }
    }

    (ttft_max, chunk_max)
}

/// Parses a recorded timeout duration in ms after the first matching phase marker.
pub(super) fn parse_phase_timeout_ms(error_msg: &str, markers: &[&str]) -> Option<u64> {
    let marker = markers
        .iter()
        .find_map(|m| error_msg.find(m).map(|idx| (idx, m.len())))?;
    let rest = &error_msg[marker.0 + marker.1..];
    let end = rest.find("ms")?;
    rest[..end].trim().parse::<u64>().ok()
}

/// A recorded `headers`-phase timeout. Production names the phase by its
/// config hint: streaming errors say `ttft` (`streaming::pipeline`
/// renames `Headers`), older/unary rows say `headers`. Both parse.
#[cfg(test)]
pub(super) fn parse_headers_timeout_ms(error_msg: &str) -> Option<u64> {
    parse_phase_timeout_ms(error_msg, TTFT_PHASE_MARKERS)
}
