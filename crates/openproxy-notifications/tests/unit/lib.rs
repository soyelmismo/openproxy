use super::*;
use rusqlite::params;

fn fresh_db() -> Connection {
    openproxy_db::testing::open_in_memory()
}

#[test]
fn insert_and_dedup() {
    let conn = fresh_db();
    let payload = serde_json::json!({"provider_id":"p1","model_id":"m1"});
    let id1 = insert(&conn, KIND_MODEL_NEW, &payload, Some("p1:m1"), Some("p1")).unwrap();
    let id2 = insert(&conn, KIND_MODEL_NEW, &payload, Some("p1:m1"), Some("p1")).unwrap();
    assert!(id1.is_some());
    // Segundo insert del mismo día se deduplica y devuelve el id existente.
    assert_eq!(id1, id2);
}

#[test]
fn unread_count_works() {
    let conn = fresh_db();
    assert_eq!(unread_count(&conn).unwrap(), 0);
    insert(
        &conn,
        KIND_MODEL_NEW,
        &serde_json::json!({}),
        Some("p1:m1"),
        Some("p1"),
    )
    .unwrap();
    insert(
        &conn,
        KIND_MODEL_NEW,
        &serde_json::json!({}),
        Some("p1:m2"),
        Some("p1"),
    )
    .unwrap();
    assert_eq!(unread_count(&conn).unwrap(), 2);
    let id = list(&conn, true, 10, None).unwrap()[0].id;
    mark_read(&conn, id).unwrap();
    assert_eq!(unread_count(&conn).unwrap(), 1);
}

#[test]
fn mark_all_read_works() {
    let conn = fresh_db();
    insert(
        &conn,
        KIND_MODEL_NEW,
        &serde_json::json!({}),
        Some("p1:m1"),
        Some("p1"),
    )
    .unwrap();
    insert(
        &conn,
        KIND_MODEL_NEW,
        &serde_json::json!({}),
        Some("p1:m2"),
        Some("p1"),
    )
    .unwrap();
    assert_eq!(mark_all_read(&conn).unwrap(), 2);
    assert_eq!(unread_count(&conn).unwrap(), 0);
}

#[test]
fn delete_system_allowed_model_not() {
    let conn = fresh_db();
    let sys_id = insert(
        &conn,
        KIND_SYSTEM,
        &serde_json::json!({"code":"x","message":"y"}),
        Some("x"),
        None,
    )
    .unwrap()
    .unwrap();
    let model_id = insert(
        &conn,
        KIND_MODEL_NEW,
        &serde_json::json!({}),
        Some("p1:m1"),
        Some("p1"),
    )
    .unwrap()
    .unwrap();
    // system rows are immediately deletable, model_new rows are kept
    // for RETENTION_DAYS
    assert!(delete(&conn, sys_id).unwrap());
    assert!(!delete(&conn, model_id).unwrap());
    assert!(
        list(&conn, false, 10, None)
            .unwrap()
            .iter()
            .all(|r| r.id != sys_id)
    );
    assert!(
        list(&conn, false, 10, None)
            .unwrap()
            .iter()
            .any(|r| r.id == model_id)
    );
}

#[test]
fn archive_hides_from_list() {
    let conn = fresh_db();
    let id = insert(
        &conn,
        KIND_MODEL_NEW,
        &serde_json::json!({}),
        Some("p1:m1"),
        Some("p1"),
    )
    .unwrap()
    .unwrap();
    assert_eq!(list(&conn, false, 10, None).unwrap().len(), 1);
    archive(&conn, id).unwrap();
    assert_eq!(list(&conn, false, 10, None).unwrap().len(), 0);
}

#[test]
fn archive_all_hides_all_from_list() {
    let conn = fresh_db();
    insert(
        &conn,
        KIND_MODEL_NEW,
        &serde_json::json!({}),
        Some("p1:m1"),
        Some("p1"),
    )
    .unwrap();
    insert(
        &conn,
        KIND_SYSTEM,
        &serde_json::json!({}),
        Some("p1:m2"),
        Some("p1"),
    )
    .unwrap();
    assert_eq!(list(&conn, false, 10, None).unwrap().len(), 2);
    let count = archive_all(&conn).unwrap();
    assert_eq!(count, 2);
    assert_eq!(list(&conn, false, 10, None).unwrap().len(), 0);
    assert_eq!(unread_count(&conn).unwrap(), 0);
}

#[test]
fn list_pagination_with_before_id() {
    let conn = fresh_db();
    for i in 0..5 {
        insert(
            &conn,
            KIND_MODEL_NEW,
            &serde_json::json!({"i": i}),
            Some(&format!("p1:m{i}")),
            Some("p1"),
        )
        .unwrap();
    }
    let all = list(&conn, false, 100, None).unwrap();
    assert_eq!(all.len(), 5);
    let mid_id = all[2].id;
    let before = list(&conn, false, 100, Some(mid_id)).unwrap();
    assert!(
        before.iter().all(|r| r.id < mid_id),
        "before_id should exclude id >= mid_id"
    );
    assert_eq!(before.len(), 2);
}

#[test]
fn record_system_dedupes_by_code() {
    let conn = fresh_db();
    let id1 = record_system(&conn, "discovery_failed", "boom", Some("p1"), None).unwrap();
    let id2 = record_system(&conn, "discovery_failed", "boom-again", Some("p1"), None).unwrap();
    // Same code within 24h collapses to the same row.
    assert_eq!(id1, id2);
    assert_eq!(unread_count(&conn).unwrap(), 1);
}

// `unread_count` MUST filter `archived_at IS NULL` alongside `read_at IS
// NULL`: archive does not touch `read_at`, so an archived-but-unread row
// would keep the badge from dropping after a dismiss.
#[test]
fn archived_rows_excluded_from_unread_count() {
    let conn = fresh_db();
    let id = insert(
        &conn,
        KIND_MODEL_NEW,
        &serde_json::json!({}),
        Some("p1:m1"),
        Some("p1"),
    )
    .unwrap()
    .unwrap();
    assert_eq!(unread_count(&conn).unwrap(), 1);
    archive(&conn, id).unwrap();
    assert_eq!(unread_count(&conn).unwrap(), 0);
    let row = list(&conn, false, 10, None).unwrap();
    assert!(row.is_empty(), "archived row should be hidden from list");
}

// `mark_all_read` MUST filter `archived_at IS NULL`: archived rows are
// immutable apart from `archived_at`, and the returned count feeds the
// client's "N rows updated" readout.
#[test]
fn mark_all_read_skips_archived_rows() {
    let conn = fresh_db();
    let id_active = insert(
        &conn,
        KIND_MODEL_NEW,
        &serde_json::json!({}),
        Some("p1:active"),
        Some("p1"),
    )
    .unwrap()
    .unwrap();
    let id_archived = insert(
        &conn,
        KIND_MODEL_NEW,
        &serde_json::json!({}),
        Some("p1:archived"),
        Some("p1"),
    )
    .unwrap()
    .unwrap();
    archive(&conn, id_archived).unwrap();
    let changed = mark_all_read(&conn).unwrap();
    assert_eq!(changed, 1, "mark_all_read should skip archived rows");
    assert_eq!(unread_count(&conn).unwrap(), 0);
    // raw columns: list() hides archived rows
    let active_read_at: Option<String> = conn
        .query_row(
            "SELECT read_at FROM notifications WHERE id = ?1",
            params![id_active],
            |row| row.get(0),
        )
        .unwrap();
    let archived_read_at: Option<String> = conn
        .query_row(
            "SELECT read_at FROM notifications WHERE id = ?1",
            params![id_archived],
            |row| row.get(0),
        )
        .unwrap();
    assert!(active_read_at.is_some(), "active row should be marked read");
    assert!(
        archived_read_at.is_none(),
        "archived row should NOT be marked read by mark_all_read"
    );
}

#[tokio::test]
async fn test_broadcast_one_releases_lock_without_blocking() {
    init_broadcast();
    let conn = fresh_db();
    let payload = serde_json::json!({"test": "data"});
    let id = insert(
        &conn,
        KIND_MODEL_NEW,
        &payload,
        Some("p_test:m_test"),
        Some("p_test"),
    )
    .unwrap()
    .unwrap();
    let res = broadcast_one(&conn, id, KIND_MODEL_NEW, &payload);
    assert!(res.is_ok());
}
