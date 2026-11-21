//! Persistence tests for per-combo phased timeout overrides.

use crate::combos::{
    clone_combo, create_combo, get_combo, list_combos, update_combo_timeout_overrides,
};
use crate::conn::DbPool;
use openproxy_types::combos::{ComboTimeoutOverrides, Strategy};

fn fresh_pool() -> DbPool {
    DbPool::test_pool_with_prefix("openproxy-timeout-test").expect("open pool")
}

fn fixture() -> ComboTimeoutOverrides {
    ComboTimeoutOverrides {
        connect_ms: Some(5_000),
        request_send_ms: Some(30_000),
        ttft_ms: Some(60_000),
        idle_chunk_ms: Some(15_000),
        total_ms: Some(600_000),
        rotation_budget_ms: Some(45_000),
    }
}

#[test]
fn combo_timeout_overrides_persist_clone_and_clear() {
    let pool = fresh_pool();
    let mut conn = pool.writer();
    let id = create_combo(&conn, "timeout-combo", Strategy::Priority, 1).expect("create");

    update_combo_timeout_overrides(&conn, id, Some(&fixture())).expect("set overrides");
    let stored = get_combo(&conn, id).unwrap().unwrap();
    assert_eq!(stored.timeout_overrides.as_deref(), Some(&fixture()));

    // Hot read-back through a reader connection: a committed write is visible
    // immediately, without reopening the pool or restarting the process.
    {
        let reader = pool.reader();
        let from_reader = get_combo(&reader, id).unwrap().unwrap();
        assert_eq!(from_reader.timeout_overrides.as_deref(), Some(&fixture()));
    }

    // The list projection reads the same JSON column.
    let listed = list_combos(&conn).expect("list");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].timeout_overrides.as_deref(), Some(&fixture()));

    // A clone copies the object; clearing the copy must not touch the source.
    let cloned = clone_combo(&mut conn, id, Some("timeout-copy")).expect("clone");
    let copy = get_combo(&conn, cloned).unwrap().unwrap();
    assert_eq!(copy.timeout_overrides.as_deref(), Some(&fixture()));
    update_combo_timeout_overrides(&conn, cloned, None).expect("clear copy");
    assert_eq!(
        get_combo(&conn, cloned).unwrap().unwrap().timeout_overrides,
        None
    );
    assert_eq!(
        get_combo(&conn, id)
            .unwrap()
            .unwrap()
            .timeout_overrides
            .as_deref(),
        Some(&fixture()),
        "clearing the copy must not touch the source"
    );

    // `{}` means "inherit every phase": normalized to NULL, never stored as an
    // empty object that would make "has overrides" ambiguous.
    update_combo_timeout_overrides(&conn, id, Some(&ComboTimeoutOverrides::default()))
        .expect("empty resets");
    assert_eq!(
        get_combo(&conn, id).unwrap().unwrap().timeout_overrides,
        None
    );

    // An invalid phase never reaches the database and never disturbs the
    // stored object.
    update_combo_timeout_overrides(&conn, id, Some(&fixture())).expect("re-set overrides");
    let mut out_of_range = fixture();
    out_of_range.ttft_ms = Some(0);
    assert!(update_combo_timeout_overrides(&conn, id, Some(&out_of_range)).is_err());
    assert_eq!(
        get_combo(&conn, id)
            .unwrap()
            .unwrap()
            .timeout_overrides
            .as_deref(),
        Some(&fixture())
    );

    // Clearing drops the column; the combo inherits every phase again.
    update_combo_timeout_overrides(&conn, id, None).expect("clear overrides");
    assert_eq!(
        get_combo(&conn, id).unwrap().unwrap().timeout_overrides,
        None
    );
}
