use super::*;

fn fresh_db() -> Connection {
    crate::testing::open_in_memory()
}

#[test]
fn insert_and_dedup() {
    let conn = fresh_db();
    let payload = serde_json::json!({"provider_id":"p1","model_id":"m1"});
    let id1 = insert(&conn, "model_new", &payload, Some("p1:m1"), Some("p1")).unwrap();
    let id2 = insert(&conn, "model_new", &payload, Some("p1:m1"), Some("p1")).unwrap();
    assert!(id1.is_some());
    assert_eq!(id1, id2);
}

fn ins(conn: &Connection, dedup: &str) -> i64 {
    insert(
        conn,
        "model_new",
        &serde_json::json!({}),
        Some(dedup),
        Some("p1"),
    )
    .unwrap()
    .unwrap()
}

#[test]
fn unread_count_and_read() {
    let conn = fresh_db();
    assert_eq!(unread_count(&conn).unwrap(), 0);
    ins(&conn, "p1:m1");
    ins(&conn, "p1:m2");
    assert_eq!(unread_count(&conn).unwrap(), 2);
    let id = list(&conn, true, 10, None).unwrap()[0].id;
    mark_read(&conn, id).unwrap();
    assert_eq!(unread_count(&conn).unwrap(), 1);
}

#[test]
fn mark_all_read_skips_archived() {
    let conn = fresh_db();
    let id_active = ins(&conn, "p1:active");
    let id_archived = ins(&conn, "p1:archived");
    archive(&conn, id_archived).unwrap();
    assert_eq!(mark_all_read(&conn).unwrap(), 1);
    assert_eq!(unread_count(&conn).unwrap(), 0);

    let active: Option<String> = conn
        .query_row(
            "SELECT read_at FROM notifications WHERE id = ?1",
            params![id_active],
            |r| r.get(0),
        )
        .unwrap();
    let archived: Option<String> = conn
        .query_row(
            "SELECT read_at FROM notifications WHERE id = ?1",
            params![id_archived],
            |r| r.get(0),
        )
        .unwrap();
    assert!(active.is_some() && archived.is_none());
}

#[test]
fn test_insert_many_large_batch() {
    let conn = fresh_db();
    let count = 350;
    let rows: Vec<_> = (0..count)
        .map(|i| {
            (
                serde_json::json!({"item": i}),
                Some(format!("dedup_{i}")),
                Some("test_provider".to_string()),
            )
        })
        .collect();
    let inserted = insert_many(&conn, "model_new", &rows).unwrap();
    assert_eq!(inserted.len(), count);
    let reinserted = insert_many(&conn, "model_new", &rows).unwrap();
    assert_eq!(inserted, reinserted);
}

#[test]
fn prune_keeps_old_unread_deletes_old_read_and_archived() {
    let conn = fresh_db();
    let old_unread = ins(&conn, "old_unread");
    let old_read = ins(&conn, "old_read");
    let old_archived = ins(&conn, "old_archived");
    let fresh_unread = ins(&conn, "fresh_unread");
    mark_read(&conn, old_read).unwrap();
    archive(&conn, old_archived).unwrap();

    conn.execute(
        "UPDATE notifications SET created_at = datetime('now', '-2 days') WHERE id IN (?1, ?2, ?3)",
        params![old_unread, old_read, old_archived],
    )
    .unwrap();
    assert_eq!(prune(&conn).unwrap(), 2);

    let survivors: Vec<i64> = conn
        .prepare("SELECT id FROM notifications ORDER BY id")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .filter_map(std::result::Result::ok)
        .collect();
    assert!(survivors.contains(&old_unread) && survivors.contains(&fresh_unread));
    assert!(!survivors.contains(&old_read) && !survivors.contains(&old_archived));
}

#[test]
fn list_and_unread_count_apply_one_day_window() {
    let conn = fresh_db();
    let fresh = ins(&conn, "win:fresh");
    let stale = ins(&conn, "win:stale");
    conn.execute(
        "UPDATE notifications SET created_at = datetime('now', '-2 days') WHERE id = ?1",
        params![stale],
    )
    .unwrap();
    let ids: Vec<i64> = list(&conn, false, 50, None)
        .unwrap()
        .into_iter()
        .map(|r| r.id)
        .collect();
    assert!(ids.contains(&fresh) && !ids.contains(&stale));
    assert_eq!(unread_count(&conn).unwrap(), 1);
}
