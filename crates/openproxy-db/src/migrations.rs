//! Embedded migration runner.
//!
//! Migration files live under `crates/openproxy-db/migrations/` and are
//! embedded at compile time via `include_str!`. Versions are the six-digit
//! numeric prefix of the filename. The runner is idempotent: a second
//! invocation against an already-migrated DB applies zero new versions.

use openproxy_types::{CoreError, Result};
use rusqlite::Connection;
use std::fmt::Write;

use crate::error::with_busy_retry;

struct Migration {
    version: i64,
    name: &'static str,
    sql: &'static str,
}

include!(concat!(env!("OUT_DIR"), "/migrations_generated.rs"));

fn collect_pending_migrations(conn: &Connection) -> Result<Vec<&'static Migration>> {
    let applied = load_applied_versions(conn)?;
    let mut pending: Vec<&'static Migration> = MIGRATIONS
        .iter()
        .filter(|m| !applied.contains(&m.version))
        .collect();
    pending.sort_by_key(|m| m.version);
    Ok(pending)
}

fn set_pragma_foreign_keys(conn: &Connection, enabled: bool) -> Result<()> {
    let sql = if enabled {
        "PRAGMA foreign_keys = ON"
    } else {
        "PRAGMA foreign_keys = OFF"
    };
    conn.execute_batch(sql).map_err(|e| CoreError::Migration {
        version: 0,
        message: format!("{sql}: {e}"),
    })
}

fn build_versions_insert_sql(pending: &[&Migration]) -> String {
    let mut insert_sql = String::with_capacity(64 + pending.len() * 12);
    insert_sql.push_str("INSERT OR IGNORE INTO schema_migrations(version) VALUES ");
    for (i, m) in pending.iter().enumerate() {
        if i > 0 {
            insert_sql.push(',');
        }
        let _ = write!(&mut insert_sql, "({})", m.version);
    }
    insert_sql
}

fn apply_migration_batch(conn: &mut Connection, pending: &[&Migration]) -> Result<()> {
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| CoreError::Migration {
            version: 0,
            message: format!("begin tx: {e}"),
        })?;

    for m in pending {
        tx.execute_batch(m.sql).map_err(|e| CoreError::Migration {
            version: m.version,
            message: format!("{}: {}", m.name, e),
        })?;
    }

    let insert_sql = build_versions_insert_sql(pending);
    tx.execute_batch(&insert_sql)
        .map_err(|e| CoreError::Migration {
            version: 0,
            message: format!("insert into schema_migrations: {e}"),
        })?;

    tx.commit().map_err(|e| CoreError::Migration {
        version: 0,
        message: format!("commit: {e}"),
    })?;

    Ok(())
}

fn run_migrations_with_fk_guard(
    conn: &mut Connection,
    pending: &[&Migration],
    needs_fk_off: bool,
) -> Result<()> {
    if !needs_fk_off {
        return apply_migration_batch_with_retry(conn, pending);
    }
    set_pragma_foreign_keys(conn, false)?;
    let res = apply_migration_batch_with_retry(conn, pending);
    let fk_res = set_pragma_foreign_keys(conn, true);
    res.and(fk_res)
}

/// [`apply_migration_batch`] with the whole `BEGIN IMMEDIATE` → `COMMIT`
/// window inside `with_busy_retry`.
///
/// `TransactionBehavior::Immediate` takes a RESERVED lock at `BEGIN`, which
/// races with another process holding the writer, e.g. a crash-restart loop
/// where a previous instance is still flushing its WAL. The per-connection
/// `busy_timeout` of 5s absorbs it most of the time; once it expires, `BEGIN`
/// fails with `SQLITE_BUSY` and the whole transaction is retried on the
/// `BUSY_RETRY_DELAYS` backoff. No explicit rollback is needed, since a failed
/// `BEGIN` leaves no transaction open.
fn apply_migration_batch_with_retry(conn: &mut Connection, pending: &[&Migration]) -> Result<()> {
    with_busy_retry("migrations::apply_batch", || {
        apply_migration_batch(conn, pending)
    })
    .inspect_err(|e| {
        tracing::error!(
            error = %e,
            "migration batch failed (including BUSY retries)",
        );
    })
}

/// Apply pending migrations on `conn`.
pub fn run(conn: &mut Connection) -> Result<()> {
    ensure_tracking_table(conn)?;

    let pending = collect_pending_migrations(conn)?;
    if pending.is_empty() {
        return Ok(());
    }

    let needs_fk_off = pending
        .iter()
        .any(|m| m.sql.contains("PRAGMA foreign_keys = OFF"));
    run_migrations_with_fk_guard(conn, &pending, needs_fk_off)?;

    // `cost::backfill_usage_pricing` used to run inline here. That full-table
    // scan took tens of seconds on large DBs and blocked the listener socket at
    // boot, so the server runs it through the background `BackfillService`.

    Ok(())
}

fn ensure_tracking_table(conn: &Connection) -> Result<()> {
    conn.execute(
        "CREATE TABLE IF NOT EXISTS schema_migrations (\
            version    INTEGER PRIMARY KEY,\
            applied_at TEXT NOT NULL DEFAULT (datetime('now'))\
         )",
        [],
    )
    .map_err(crate::error::map_db_error)?;
    Ok(())
}

fn load_applied_versions(conn: &Connection) -> Result<std::collections::HashSet<i64>> {
    let mut stmt = conn
        .prepare("SELECT version FROM schema_migrations")
        .map_err(crate::error::map_db_error)?;
    let rows = stmt
        .query_map([], |row| row.get::<_, i64>(0))
        .map_err(crate::error::map_db_error)?;
    let mut set = std::collections::HashSet::new();
    for r in rows {
        let v = r.map_err(crate::error::map_db_error)?;
        set.insert(v);
    }
    Ok(set)
}

#[cfg(test)]
#[path = "../tests/unit/migrations.rs"]
mod tests;
