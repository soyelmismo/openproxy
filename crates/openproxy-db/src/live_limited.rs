//! Per-(account, model) "live-limited" sentinels.
//!
//! See `docs/specs/antigravity-gaps-p2.md` §4 (GAP-6) for the full
//! rationale. The four public functions are pure CRUD on the
//! `live_limited_models` table; callers are responsible for choosing
//! the TTL.

use openproxy_types::error::Result;
use openproxy_types::ids::{AccountId, ModelId};
use rusqlite::{Connection, OptionalExtension, params};

/// Centralised SQLite table name. AGENTS.md §6 prohibits hardcoded table
/// names in queries, so the migration, the `MIGRATIONS` array and any
/// `pragma_table_info` / `DELETE FROM sqlite_sequence` call share this one
/// source of truth.
pub const TABLE_LIVE_LIMITED: &str = "live_limited_models";

/// Insert (or refresh) a live-limit row.
///
/// `until_ts` is a chronologically-comparable RFC 3339 string (same
/// convention as `target_cooldowns.cooldown_until`).
pub fn mark_limited(
    conn: &Connection,
    account_id: AccountId,
    model_id: &ModelId,
    until_ts: &str,
    reason: &str,
) -> Result<()> {
    conn.execute(
        &format!(
            "INSERT INTO {TABLE_LIVE_LIMITED} (account_id, model_id, until_ts, reason) \
             VALUES (?1, ?2, ?3, ?4) \
             ON CONFLICT(account_id, model_id) DO UPDATE SET \
                 until_ts = excluded.until_ts, \
                 reason   = excluded.reason"
        ),
        params![account_id.0, model_id.as_str(), until_ts, reason],
    )
    .map_err(crate::error::map_db_error)?;
    Ok(())
}

/// Remove all live-limit rows for an account whose `until_ts` has
/// already passed. Active rows (`until_ts > now`) are preserved so
/// that a `mark_limited` racing after a quota refresh is not silently
/// wiped (see §4.4 "Race condition" in
/// `docs/specs/antigravity-gaps-p2.md`).
///
/// Returns the number of rows deleted (0 if the account had no
/// expired rows).
pub fn clear_for_account(conn: &Connection, account_id: AccountId) -> Result<usize> {
    let now = chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string();
    let n = conn
        .execute(
            &format!(
                "DELETE FROM {TABLE_LIVE_LIMITED} \
                 WHERE account_id = ?1 AND until_ts <= ?2"
            ),
            params![account_id.0, now],
        )
        .map_err(crate::error::map_db_error)?;
    Ok(n)
}

/// `true` if `(account_id, model_id)` has a live-limit row whose
/// `until_ts` is still in the future. A row whose `until_ts` we
/// cannot parse is treated as inactive (defensive — better to let a
/// request through than to permanently exclude).
pub fn is_limited(conn: &Connection, account_id: AccountId, model_id: &ModelId) -> Result<bool> {
    let row: Option<String> = conn
        .query_row(
            &format!(
                "SELECT until_ts FROM {TABLE_LIVE_LIMITED} \
                 WHERE account_id = ?1 AND model_id = ?2"
            ),
            params![account_id.0, model_id.as_str()],
            |r| r.get(0),
        )
        .optional()
        .map_err(crate::error::map_db_error)?;
    let Some(until_str) = row else {
        return Ok(false);
    };
    let Ok(until_dt) = openproxy_types::timestamp::parse_timestamp(&until_str) else {
        return Ok(false);
    };
    Ok(chrono::Utc::now() < until_dt)
}

/// `true` if there is any row for `(account_id, model_id)`, regardless
/// of whether the `until_ts` has passed. Used by callers that need the
/// raw "exists" signal (e.g. observability / debugging).
pub fn has_row(conn: &Connection, account_id: AccountId, model_id: &ModelId) -> Result<bool> {
    let n: i64 = conn
        .query_row(
            &format!(
                "SELECT COUNT(*) FROM {TABLE_LIVE_LIMITED} \
                 WHERE account_id = ?1 AND model_id = ?2"
            ),
            params![account_id.0, model_id.as_str()],
            |r| r.get(0),
        )
        .map_err(crate::error::map_db_error)?;
    Ok(n > 0)
}

#[cfg(test)]
#[path = "../tests/unit/live_limited.rs"]
mod tests;

// Adversarial tests for live_limited_models
#[cfg(test)]
#[path = "../tests/unit/live_limited__adversarial_tests.rs"]
mod adversarial_tests;
