use crate::DbPool;
use openproxy_types::CoreError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DummyId(pub i64);

define_column_updaters! {
    table: "combos",
    id_type: DummyId,
    id_field: |id| id.0,
    not_found: |id| CoreError::ComboNotFound(id.0),
    pub fn test_update_cooldown_base(base: Option<u64> => base.map(|v| v as i64)) => "cooldown_base_secs";
}

define_column_updaters! {
    table: "combo_targets",
    id_type: DummyId,
    id_field: |id| id.0,
    pub fn test_update_target_priority(priority: u32 => priority as i64) => "priority_order";
}

#[test]
fn test_macro_updater_not_found() {
    let pool = DbPool::test_pool().expect("pool");
    let conn = pool.writer();
    let err = test_update_cooldown_base(&conn, DummyId(999999), Some(10)).unwrap_err();
    match err {
        CoreError::ComboNotFound(id) => assert_eq!(id, 999999),
        other => panic!("expected ComboNotFound, got {other:?}"),
    }
    let res = test_update_target_priority(&conn, DummyId(999999), 5);
    assert!(res.is_ok());
}
