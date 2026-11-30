//! Notification persistence and DAO operations.

use openproxy_types::Result;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NotificationRow {
    pub id: i64,
    pub kind: String,
    pub payload: serde_json::Value,
    pub read_at: Option<String>,
    pub archived_at: Option<String>,
    pub created_at: String,
    pub dedup_key: Option<String>,
    pub provider_id: Option<String>,
}

crate::def_table_select!(
    notification_select,
    "notifications",
    "id, kind, payload_json, read_at, archived_at, created_at, dedup_key, provider_id"
);

crate::def_table_select!(notification_id_select, "notifications", "id");

crate::def_table_select!(notification_dedup_select, "notifications", "id, dedup_key");

crate::def_table_select!(
    notification_created_at_select,
    "notifications",
    "created_at"
);

impl crate::crud::FromRow for NotificationRow {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        crate::map_row_struct!(row, NotificationRow {
            id: 0,
            kind: 1,
            payload: @json_or_default(2),
            read_at: 3,
            archived_at: 4,
            created_at: 5,
            dedup_key: 6,
            provider_id: 7,
        })
    }
}

/// Insert a notification row. `INSERT OR IGNORE` lets the dedup unique index
/// drop duplicates within the same UTC day.
///
/// Returns the new row id, or the id of the deduped row when the lookup finds
/// it. `None` means the insert was ignored and no existing row could be
/// located.
pub fn insert(
    conn: &Connection,
    kind: &str,
    payload: &serde_json::Value,
    dedup_key: Option<&str>,
    provider_id: Option<&str>,
) -> Result<Option<i64>> {
    let payload_str = serde_json::to_string(payload).map_err(|e| {
        openproxy_types::error::CoreError::Validation(format!(
            "serialize notification payload: {e}"
        ))
    })?;
    let changed = conn
        .execute(
            "INSERT OR IGNORE INTO notifications (kind, payload_json, dedup_key, provider_id)
             VALUES (?1, ?2, ?3, ?4)",
            params![kind, payload_str, dedup_key, provider_id],
        )
        .map_err(crate::error::map_db_error_ctx("insert notification"))?;
    if changed == 0 {
        dedup_notification_id(conn, kind, dedup_key)
    } else {
        Ok(Some(conn.last_insert_rowid()))
    }
}

fn dedup_notification_id(
    conn: &Connection,
    kind: &str,
    dedup_key: Option<&str>,
) -> Result<Option<i64>> {
    let Some(dk) = dedup_key else {
        return Ok(None);
    };
    conn.query_row(
        notification_id_select!(
            "WHERE kind = ?1 AND dedup_key = ?2 AND date(created_at) = date('now') \
             LIMIT 1"
        ),
        params![kind, dk],
        |row| row.get(0),
    )
    .optional()
    .map_err(crate::error::map_db_error_ctx(
        "query dedup notification id",
    ))
}

fn build_notification_chunk_params(
    kind: &str,
    chunk: &[(serde_json::Value, Option<String>, Option<String>)],
) -> Result<Vec<rusqlite::types::Value>> {
    let mut params = Vec::with_capacity(chunk.len() * 4);
    for row in chunk {
        params.push(kind.to_owned().into());
        let payload_str = serde_json::to_string(&row.0).map_err(|e| {
            openproxy_types::error::CoreError::Validation(format!(
                "serialize notification payload: {e}"
            ))
        })?;
        params.push(payload_str.into());
        params.push(
            row.1
                .as_ref()
                .map_or(rusqlite::types::Value::Null, |k| k.to_owned().into()),
        );
        params.push(
            row.2
                .as_ref()
                .map_or(rusqlite::types::Value::Null, |p| p.to_owned().into()),
        );
    }
    Ok(params)
}

fn collect_inserted_ids(
    mut rows: rusqlite::Rows<'_>,
) -> Result<(std::collections::HashMap<String, i64>, Vec<i64>)> {
    let mut inserted_ids_by_dedup = std::collections::HashMap::new();
    let mut inserted_ids_no_dedup = Vec::new();

    while let Some(r) = rows.next().map_err(crate::error::map_db_error)? {
        let id: i64 = r.get(0).map_err(crate::error::map_db_error)?;
        let dedup_key: Option<String> = r.get(1).map_err(crate::error::map_db_error)?;
        if let Some(dk) = dedup_key {
            inserted_ids_by_dedup.insert(dk, id);
        } else {
            inserted_ids_no_dedup.push(id);
        }
    }
    Ok((inserted_ids_by_dedup, inserted_ids_no_dedup))
}

fn execute_insert_chunk(
    conn: &Connection,
    kind: &str,
    chunk: &[(serde_json::Value, Option<String>, Option<String>)],
) -> Result<(std::collections::HashMap<String, i64>, Vec<i64>)> {
    let sql = crate::batch::build_insert_sql(
        "INSERT OR IGNORE INTO",
        "notifications",
        &["kind", "payload_json", "dedup_key", "provider_id"],
        chunk.len(),
        Some("RETURNING id, dedup_key"),
    );
    let params = build_notification_chunk_params(kind, chunk)?;
    let mut stmt = conn.prepare(&sql).map_err(crate::error::map_db_error)?;
    let returned_rows = stmt
        .query(rusqlite::params_from_iter(params))
        .map_err(crate::error::map_db_error)?;

    collect_inserted_ids(returned_rows)
}

fn collect_missing_dedup_keys<'a>(
    chunk: &'a [(serde_json::Value, Option<String>, Option<String>)],
    inserted_ids_by_dedup: &std::collections::HashMap<String, i64>,
) -> Vec<&'a str> {
    chunk
        .iter()
        .filter_map(|row| row.1.as_deref())
        .filter(|dk| !inserted_ids_by_dedup.contains_key(*dk))
        .collect()
}

fn fetch_existing_dedup_ids(
    conn: &Connection,
    kind: &str,
    dedup_keys: &[&str],
) -> Result<std::collections::HashMap<String, i64>> {
    let missing_rows: Vec<(i64, String)> = crate::batch::query_in_chunks_with_params(
        conn,
        notification_dedup_select!(
            "WHERE kind = ? AND dedup_key IN ({}) AND date(created_at) = date('now')"
        ),
        &[&kind as &dyn rusqlite::ToSql],
        dedup_keys,
        crate::batch::DEFAULT_CHUNK_SIZE,
        |r| crate::map_row_tuple!(r => (0, 1)),
    )
    .map_err(crate::error::map_db_error)?;

    Ok(missing_rows.into_iter().map(|(id, dk)| (dk, id)).collect())
}

fn resolve_notification_row_id(
    row: &(serde_json::Value, Option<String>, Option<String>),
    inserted_ids_by_dedup: &std::collections::HashMap<String, i64>,
    existing_ids: &std::collections::HashMap<String, i64>,
    inserted_ids_no_dedup: &[i64],
    no_dedup_idx: &mut usize,
) -> Option<i64> {
    if let Some(dk) = &row.1 {
        inserted_ids_by_dedup
            .get(dk)
            .copied()
            .or_else(|| existing_ids.get(dk).copied())
    } else {
        let id = inserted_ids_no_dedup.get(*no_dedup_idx).copied();
        *no_dedup_idx += 1;
        id
    }
}

fn process_notification_chunk(
    conn: &Connection,
    kind: &str,
    chunk: &[(serde_json::Value, Option<String>, Option<String>)],
    all_results: &mut Vec<(i64, serde_json::Value)>,
) -> Result<()> {
    let (inserted_by_dedup, inserted_no_dedup) = execute_insert_chunk(conn, kind, chunk)?;
    let missing_keys = collect_missing_dedup_keys(chunk, &inserted_by_dedup);
    let existing_ids = if missing_keys.is_empty() {
        std::collections::HashMap::new()
    } else {
        fetch_existing_dedup_ids(conn, kind, &missing_keys)?
    };

    let mut no_dedup_idx = 0;
    for row in chunk {
        if let Some(id) = resolve_notification_row_id(
            row,
            &inserted_by_dedup,
            &existing_ids,
            &inserted_no_dedup,
            &mut no_dedup_idx,
        ) {
            all_results.push((id, row.0.clone()));
        }
    }
    Ok(())
}

/// Batched `INSERT OR IGNORE`. Returns `(id, payload)` per inserted or deduped
/// row.
pub fn insert_many(
    conn: &Connection,
    kind: &str,
    rows: &[(serde_json::Value, Option<String>, Option<String>)], // (payload, dedup_key, provider_id)
) -> Result<Vec<(i64, serde_json::Value)>> {
    if rows.is_empty() {
        return Ok(Vec::new());
    }

    let mut all_results = Vec::with_capacity(rows.len());

    let chunk_size =
        (crate::batch::SQLITE_MAX_VARIABLE_NUMBER / 4).clamp(1, crate::batch::DEFAULT_CHUNK_SIZE);
    for chunk in rows.chunks(chunk_size) {
        process_notification_chunk(conn, kind, chunk, &mut all_results)?;
    }

    Ok(all_results)
}

pub fn get_created_at(conn: &Connection, id: i64) -> Result<Option<String>> {
    conn.query_row(
        notification_created_at_select!("WHERE id = ?1"),
        params![id],
        |row| row.get(0),
    )
    .optional()
    .map_err(crate::error::map_db_error_ctx(
        "get notification created_at",
    ))
}

/// List notifications, most recent first (by descending id). Archived rows are
/// always excluded, as is anything older than [`RETENTION_DAYS`] so the tray
/// never shows entries [`prune`] is about to delete.
///
/// `unread_only` filters to `read_at IS NULL`; `limit` is clamped to
/// `[1, 200]`; `before_id` is the cursor for `id < before_id`.
///
/// `created_at` is stored as `datetime('now')` (UTC, `YYYY-MM-DD HH:MM:SS`),
/// which compares correctly against `datetime('now', '-1 day')`.
pub fn list(
    conn: &Connection,
    unread_only: bool,
    limit: i64,
    before_id: Option<i64>,
) -> Result<Vec<NotificationRow>> {
    let limit = limit.clamp(1, 200);
    let sql = if unread_only {
        notification_select!(
            "WHERE archived_at IS NULL AND read_at IS NULL \
             AND created_at >= datetime('now', ?3) \
             AND id < COALESCE(?1, 9223372036854775807) \
             ORDER BY id DESC LIMIT ?2"
        )
    } else {
        notification_select!(
            "WHERE archived_at IS NULL \
             AND created_at >= datetime('now', ?3) \
             AND id < COALESCE(?1, 9223372036854775807) \
             ORDER BY id DESC LIMIT ?2"
        )
    };

    crate::db_query_all!(
        conn,
        sql,
        params![before_id, limit, RETENTION_OFFSET],
        "list notifications"
    )
}

/// Unread, non-archived notifications inside the retention window, so the badge
/// matches what [`list`] can return.
pub fn unread_count(conn: &Connection) -> Result<i64> {
    let count: Option<i64> = crate::db_query_one!(
        conn,
        "SELECT COUNT(*) FROM notifications \
         WHERE read_at IS NULL AND archived_at IS NULL \
         AND created_at >= datetime('now', ?1)",
        params![RETENTION_OFFSET],
        |row| row.get(0),
        "unread_count"
    )?;
    Ok(count.unwrap_or(0))
}

/// Unread, unarchived rows are never pruned, however old, so the tray cannot
/// silently lose a pending alert. `created_at` and
/// `datetime('now', <offset>)` share a format, so the comparison is a plain
/// string compare on UTC timestamps.
pub const RETENTION_DAYS: i64 = 1;

/// Modifier for `datetime('now', ...)`. A constant so the visual window in
/// `list`/`unread_count` cannot drift from the delete window in [`prune`].
pub const RETENTION_OFFSET: &str = "-1 day";

/// Delete notifications older than [`RETENTION_DAYS`] that are archived or
/// read. A row with `archived_at IS NULL AND read_at IS NULL` is never
/// touched, no matter how old it is.
pub fn prune(conn: &Connection) -> Result<usize> {
    crate::db_execute!(
        conn,
        "DELETE FROM notifications \
         WHERE created_at < datetime('now', ?1) \
         AND (archived_at IS NOT NULL OR read_at IS NOT NULL)",
        params![RETENTION_OFFSET],
        "prune notifications"
    )
}

pub fn mark_read(conn: &Connection, id: i64) -> Result<()> {
    crate::db_execute!(
        conn,
        "UPDATE notifications SET read_at = datetime('now') WHERE id = ?1 AND read_at IS NULL",
        params![id],
        "mark_read"
    )?;
    Ok(())
}

pub fn mark_all_read(conn: &Connection) -> Result<usize> {
    crate::db_execute!(
        conn,
        "UPDATE notifications SET read_at = datetime('now') \
         WHERE read_at IS NULL AND archived_at IS NULL",
        [],
        "mark_all_read"
    )
}

pub fn archive_all(conn: &Connection) -> Result<usize> {
    crate::db_execute!(
        conn,
        "UPDATE notifications SET archived_at = datetime('now') \
         WHERE archived_at IS NULL",
        [],
        "archive_all"
    )
}

pub fn archive(conn: &Connection, id: i64) -> Result<()> {
    crate::db_execute!(
        conn,
        "UPDATE notifications SET archived_at = datetime('now') \
         WHERE id = ?1 AND archived_at IS NULL",
        params![id],
        "archive"
    )?;
    Ok(())
}

pub fn delete(conn: &Connection, id: i64) -> Result<bool> {
    let changed = crate::db_execute!(
        conn,
        "DELETE FROM notifications \
         WHERE id = ?1 AND ( \
             kind = 'system' \
             OR created_at < datetime('now', '-30 days') \
         )",
        params![id],
        "delete notification"
    )?;
    Ok(changed > 0)
}

#[cfg(test)]
#[path = "../tests/unit/notifications.rs"]
mod tests;
