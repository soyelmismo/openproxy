use super::*;
use crate::migrations;
use openproxy_types::ids::{AccountId, ModelId};
use rusqlite::Connection;

fn fresh_db() -> Connection {
    let mut conn = Connection::open_in_memory().expect("open in-memory");
    migrations::run(&mut conn).expect("migrations");
    // Seed one provider + account so the FK on live_limited_models holds.
    conn.execute(
        "INSERT INTO providers(id, name, base_url, auth_type, format) \
         VALUES ('antigravity', 'Antigravity', 'https://x', 'oauth', 'openai')",
        [],
    )
    .expect("seed provider");
    conn.execute(
        "INSERT INTO accounts(provider_id, label) VALUES ('antigravity', 'a1')",
        [],
    )
    .expect("seed account");
    conn
}

#[test]
fn mark_limited_then_is_limited() {
    let conn = fresh_db();
    let aid = AccountId(1);
    let mid = ModelId::new("gemini-2.5");
    let until = (chrono::Utc::now() + chrono::Duration::minutes(5)).to_rfc3339();
    mark_limited(&conn, aid, &mid, &until, "RESOURCE_EXHAUSTED").expect("mark");
    assert!(is_limited(&conn, aid, &mid).expect("is_limited"));
    assert!(has_row(&conn, aid, &mid).expect("has_row"));
}

#[test]
fn is_limited_false_when_until_in_past() {
    let conn = fresh_db();
    let aid = AccountId(1);
    let mid = ModelId::new("gemini-2.5");
    let until = (chrono::Utc::now() - chrono::Duration::minutes(1)).to_rfc3339();
    mark_limited(&conn, aid, &mid, &until, "RESOURCE_EXHAUSTED").expect("mark");
    // Row exists, but the TTL has elapsed → NOT live-limited.
    assert!(!is_limited(&conn, aid, &mid).expect("is_limited"));
    assert!(has_row(&conn, aid, &mid).expect("has_row"));
}

#[test]
fn clear_for_account_returns_rowcount() {
    // Two expired rows → cleared. A non-existent account → 0.
    let conn = fresh_db();
    let aid = AccountId(1);
    let m1 = ModelId::new("gemini-2.5");
    let m2 = ModelId::new("gemini-1.5");
    let expired = (chrono::Utc::now() - chrono::Duration::minutes(5)).to_rfc3339();
    mark_limited(&conn, aid, &m1, &expired, "RESOURCE_EXHAUSTED").expect("mark1");
    mark_limited(&conn, aid, &m2, &expired, "RESOURCE_EXHAUSTED").expect("mark2");
    assert_eq!(clear_for_account(&conn, aid).expect("clear"), 2);
    assert_eq!(clear_for_account(&conn, aid).expect("clear again"), 0);
    assert_eq!(
        clear_for_account(&conn, AccountId(999)).expect("unknown"),
        0
    );
}

#[test]
fn clear_for_account_preserves_active_rows() {
    // A mark_limited after a quota refresh writes a future until_ts, and
    // clear_for_account must not wipe it.
    let conn = fresh_db();
    let aid = AccountId(1);
    let mid = ModelId::new("gemini-2.5");
    let active = (chrono::Utc::now() + chrono::Duration::minutes(5)).to_rfc3339();
    mark_limited(&conn, aid, &mid, &active, "RESOURCE_EXHAUSTED").expect("mark");
    assert_eq!(clear_for_account(&conn, aid).expect("clear"), 0);
    assert!(is_limited(&conn, aid, &mid).expect("still limited"));
    assert!(has_row(&conn, aid, &mid).expect("row remains"));
}

#[test]
fn cascade_delete_removes_rows() {
    // ON DELETE CASCADE on the FK.
    let conn = fresh_db();
    let aid = AccountId(1);
    let mid = ModelId::new("gemini-2.5");
    let until = (chrono::Utc::now() + chrono::Duration::minutes(5)).to_rfc3339();
    mark_limited(&conn, aid, &mid, &until, "RESOURCE_EXHAUSTED").expect("mark");
    assert!(is_limited(&conn, aid, &mid).expect("is_limited"));
    conn.execute("DELETE FROM accounts WHERE id = 1", [])
        .expect("delete account");
    assert!(!is_limited(&conn, aid, &mid).expect("is_limited after"));
    assert!(!has_row(&conn, aid, &mid).expect("has_row after"));
}

#[test]
fn constant_matches_migration_filename() {
    assert_eq!(TABLE_LIVE_LIMITED, "live_limited_models");
    use openproxy_types::error::CoreError;
    let _ = CoreError::Validation("witness".into());
}
