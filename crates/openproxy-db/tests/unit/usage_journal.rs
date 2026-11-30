use super::*;

#[test]
fn pending_jobs_survive_reopening_and_keep_fifo_order() {
    let (pool, path) = crate::testing::fresh_pool();
    let first = append(&mut pool.writer(), "first").unwrap();
    let second = append(&mut pool.writer(), "second").unwrap();
    let reopened = Connection::open(path).unwrap();
    assert_eq!(
        pending(&reopened, 32).unwrap(),
        vec![(first, "first".into()), (second, "second".into())]
    );
}

#[test]
fn journal_is_bounded_without_overwriting_entries() {
    let mut conn = crate::testing::open_in_memory();
    conn.execute_batch(
        "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<100000)
        INSERT INTO usage_journal(payload) SELECT 'pending' FROM n;",
    )
    .unwrap();
    let err = append(&mut conn, "overflow").unwrap_err();
    assert!(is_capacity_exhausted(&err));
    assert!(err.is_journal_capacity_exhausted());
    assert_eq!(
        err.to_string(),
        "usage journal capacity exhausted; admission rejected"
    );
    assert_eq!(depth(&conn).unwrap(), MAX_PENDING_JOBS);
}

#[test]
fn batch_append_admits_up_to_capacity_and_rejects_the_rest() {
    let mut conn = crate::testing::open_in_memory();
    conn.execute_batch(
        "WITH RECURSIVE n(x) AS (SELECT 1 UNION ALL SELECT x+1 FROM n WHERE x<99998)
        INSERT INTO usage_journal(payload) SELECT 'pending' FROM n;",
    )
    .unwrap();
    let results = append_batch(&mut conn, &["a", "b", "c"]).unwrap();
    assert!(results[0].is_ok() && results[1].is_ok());
    assert!(is_capacity_exhausted(results[2].as_ref().unwrap_err()));
    assert_eq!(depth(&conn).unwrap(), MAX_PENDING_JOBS);
}
