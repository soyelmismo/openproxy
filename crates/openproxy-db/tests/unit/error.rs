use super::*;
use rusqlite::Connection;

#[test]
fn test_classify_unique_violation() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute(
        "CREATE TABLE t (id INTEGER PRIMARY KEY, val TEXT UNIQUE)",
        [],
    )
    .unwrap();
    conn.execute("INSERT INTO t VALUES (1, 'a')", []).unwrap();
    let err = conn
        .execute("INSERT INTO t VALUES (2, 'a')", [])
        .unwrap_err();

    assert_eq!(classify_sqlite_error(&err), DbErrorKind::UniqueViolation);
    let mapped = map_constraint_error(err, "fk error", "unique error");
    match mapped {
        CoreError::Validation(msg) => assert_eq!(msg, "unique error"),
        other => panic!("expected Validation, got {other:?}"),
    }
}

#[test]
fn test_classify_foreign_key_violation() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute("PRAGMA foreign_keys = ON", []).unwrap();
    conn.execute("CREATE TABLE parent (id INTEGER PRIMARY KEY)", [])
        .unwrap();
    conn.execute(
        "CREATE TABLE child (id INTEGER PRIMARY KEY, p_id INTEGER REFERENCES parent(id))",
        [],
    )
    .unwrap();

    let err = conn
        .execute("INSERT INTO child VALUES (1, 999)", [])
        .unwrap_err();

    assert_eq!(
        classify_sqlite_error(&err),
        DbErrorKind::ForeignKeyViolation
    );
    let mapped = map_constraint_error(err, "fk error", "unique error");
    match mapped {
        CoreError::Validation(msg) => assert_eq!(msg, "fk error"),
        other => panic!("expected Validation, got {other:?}"),
    }
}

#[test]
fn test_classify_check_violation() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute("CREATE TABLE t (val INTEGER CHECK (val > 0))", [])
        .unwrap();
    let err = conn.execute("INSERT INTO t VALUES (-1)", []).unwrap_err();

    assert_eq!(classify_sqlite_error(&err), DbErrorKind::CheckViolation);
    let mapped = map_constraint_error(err, "fk error", "unique error");
    match mapped {
        CoreError::Validation(msg) => assert!(msg.contains("check constraint violation")),
        other => panic!("expected Validation, got {other:?}"),
    }
}

#[test]
fn test_classify_other_error() {
    let conn = Connection::open_in_memory().unwrap();
    let err = conn
        .execute("SELECT * FROM nonexistent_table", [])
        .unwrap_err();

    assert_eq!(classify_sqlite_error(&err), DbErrorKind::Other);
    let mapped = map_constraint_error(err, "fk error", "unique error");
    match mapped {
        CoreError::Database { .. } => {}
        other => panic!("expected Database, got {other:?}"),
    }
}

#[test]
fn is_sqlite_busy_detects_busy_in_map_db_error() {
    // Two connections on the same in-memory DB is impossible
    // (`open_in_memory` returns a private DB per connection),
    // so we use a temp file. We force `journal_mode = WAL`
    // (so reads don't block on the writer's tx) and use
    // `BEGIN IMMEDIATE` on the blocker so its tx holds a
    // RESERVED write lock that prevents other writers.
    let dir = crate::testing::TempDir::new("openproxy-busy-test").unwrap();
    let path = dir.join("busy.db");
    let a = Connection::open(&path).unwrap();
    a.execute_batch("PRAGMA journal_mode = WAL; CREATE TABLE t (id INTEGER PRIMARY KEY);")
        .unwrap();
    a.pragma_update(None, "busy_timeout", 0i64).unwrap();
    let b = Connection::open(&path).unwrap();
    b.execute_batch("BEGIN IMMEDIATE").unwrap();
    let err = a.execute("INSERT INTO t VALUES (1)", []).unwrap_err();
    let mapped = map_db_error(err);
    b.execute_batch("ROLLBACK").unwrap();
    assert!(is_sqlite_busy(&mapped), "expected busy, got {mapped:?}");
}

#[test]
fn is_sqlite_busy_detects_busy_under_ctx_wrapper() {
    let dir = crate::testing::TempDir::new("openproxy-busy-test-ctx").unwrap();
    let path = dir.join("busy.db");
    let a = Connection::open(&path).unwrap();
    a.execute_batch("PRAGMA journal_mode = WAL; CREATE TABLE t (id INTEGER PRIMARY KEY);")
        .unwrap();
    a.pragma_update(None, "busy_timeout", 0i64).unwrap();
    let b = Connection::open(&path).unwrap();
    b.execute_batch("BEGIN IMMEDIATE").unwrap();
    let err = a.execute("INSERT INTO t VALUES (1)", []).unwrap_err();
    let mapped = map_db_error_ctx("ctx test")(err);
    b.execute_batch("ROLLBACK").unwrap();
    assert!(
        is_sqlite_busy(&mapped),
        "expected busy under ctx wrapper, got {mapped:?}",
    );
}

#[test]
fn is_sqlite_busy_returns_false_for_non_busy() {
    let conn = Connection::open_in_memory().unwrap();
    let err = conn
        .execute("SELECT * FROM nonexistent_table", [])
        .unwrap_err();
    let mapped = map_db_error(err);
    assert!(
        !is_sqlite_busy(&mapped),
        "non-busy error must not classify as busy, got {mapped:?}",
    );
}

#[test]
fn is_sqlite_busy_returns_false_for_non_database_variants() {
    let err = CoreError::Validation("not a busy".to_string());
    assert!(!is_sqlite_busy(&err));
    let err = CoreError::ProviderNotFound("acme".to_string());
    assert!(!is_sqlite_busy(&err));
}

#[test]
fn is_sqlite_busy_returns_false_for_database_with_no_source() {
    let err = CoreError::Database {
        message: "no source".to_string(),
        source: None,
    };
    assert!(!is_sqlite_busy(&err));
}

#[test]
fn with_busy_retry_succeeds_first_attempt() {
    let mut calls = 0;
    let res = with_busy_retry("test_op", || {
        calls += 1;
        Ok(42)
    });
    assert_eq!(res.unwrap(), 42);
    assert_eq!(calls, 1);
}

#[test]
fn with_busy_retry_retries_on_busy_and_succeeds() {
    let dir = crate::testing::TempDir::new("openproxy-busy-retry-test").unwrap();
    let path = dir.join("test.db");
    let conn1 = Connection::open(&path).unwrap();
    conn1
        .execute_batch("PRAGMA journal_mode = WAL; CREATE TABLE t (id INT PRIMARY KEY);")
        .unwrap();
    conn1.pragma_update(None, "busy_timeout", 0i64).unwrap();

    let conn2 = Connection::open(&path).unwrap();
    conn2.pragma_update(None, "busy_timeout", 0i64).unwrap();
    conn2.execute_batch("BEGIN IMMEDIATE").unwrap();

    let mut attempts = 0;
    let res = with_busy_retry("test_retry", || {
        attempts += 1;
        if attempts == 2 {
            let _ = conn2.execute_batch("ROLLBACK");
        }
        conn1
            .execute("INSERT INTO t VALUES (1)", [])
            .map_err(map_db_error)
    });

    assert!(res.is_ok(), "expected success after rollback, got {res:?}");
    assert_eq!(attempts, 2);
}

#[test]
fn with_busy_retry_propagates_non_busy_immediately() {
    let mut calls = 0;
    let res: Result<i32> = with_busy_retry("test_non_busy", || {
        calls += 1;
        Err(CoreError::Validation("invalid input".into()))
    });
    assert!(res.is_err());
    assert_eq!(calls, 1);
}
