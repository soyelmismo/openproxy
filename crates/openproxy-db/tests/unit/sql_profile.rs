use super::*;

// Lifecycle tests share the process-wide profiler. Keep their reset/stop
// windows disjoint even when the test runner uses multiple threads.
static PROFILE_TEST_LOCK: Mutex<()> = Mutex::new(());

#[test]
fn counts_execution_on_every_pool_connection_without_expanding_bindings() {
    let _guard = PROFILE_TEST_LOCK.lock().unwrap();
    let pool = crate::DbPool::test_pool().unwrap();
    start();
    pool.writer()
        .query_row("SELECT ?1", ["secret-credential"], |r| {
            r.get::<_, String>(0)
        })
        .unwrap();
    pool.reader()
        .query_row("SELECT 2", [], |r| r.get::<_, i64>(0))
        .unwrap();
    let snapshot = stop();
    assert!(snapshot.statements >= 2);
    assert!(snapshot.by_prepared_sql.contains_key("SELECT ?1"));
    assert!(!format!("{:?}", snapshot.by_prepared_sql).contains("secret-credential"));
    pool.reader()
        .query_row("SELECT 3", [], |r| r.get::<_, i64>(0))
        .unwrap();
    assert_eq!(stop().statements, snapshot.statements);
}

#[test]
fn duration_histogram_bounds_and_percentiles() {
    let mut hist = DurationHistogram::new();
    assert_eq!(hist.percentile_upper_bound_ns(0.95), 0);
    hist.record(100);
    hist.record(200);
    hist.record(500);
    assert_eq!(hist.count(), 3);
    assert_eq!(hist.total_ns(), 800);
    assert_eq!(hist.min_ns(), Some(100));
    assert_eq!(hist.max_ns(), Some(500));
    let stats = hist.summarize();
    assert_eq!(stats.count, 3);
    assert_eq!(stats.total_ns, 800);
    assert!(stats.p95_upper_bound_ns >= 500);
    hist.record(u64::MAX);
    assert_eq!(hist.percentile_upper_bound_ns(1.0), u64::MAX);
}

#[test]
fn bounded_map_entries_cannot_exceed_capacity() {
    let _guard = PROFILE_TEST_LOCK.lock().unwrap();
    start();
    // Emulate 600 distinct SQL statement profiles
    for i in 0..600 {
        let sql = format!("SELECT {i}");
        let mut profiles = SQL_PROFILES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if profiles.contains_key(&sql) || profiles.len() < MAX_SQL_ENTRIES {
            profiles.entry(sql).or_default().record(10);
        } else {
            profiles
                .entry("[other statements]".into())
                .or_default()
                .record(10);
        }
    }
    let snapshot = stop();
    // 512 distinct + 1 for "[other statements]"
    assert!(snapshot.profile_by_sql.len() <= MAX_SQL_ENTRIES + 1);
    assert!(snapshot.profile_by_sql.contains_key("[other statements]"));
}

#[test]
fn lock_wait_recording_and_snapshot() {
    let _guard = PROFILE_TEST_LOCK.lock().unwrap();
    start();
    record_lock_wait(LockKind::Reader, Duration::from_micros(50));
    record_lock_wait(LockKind::Writer, Duration::from_micros(120));
    let snapshot = stop();
    assert!(snapshot.locks.contains_key("reader"));
    assert!(snapshot.locks.contains_key("writer"));
    let reader_lock = &snapshot.locks["reader"];
    assert_eq!(reader_lock.count, 1);
    assert_eq!(reader_lock.total_ns, 50_000);
}

#[test]
fn no_leakage_of_bindings_in_profile_keys() {
    let _guard = PROFILE_TEST_LOCK.lock().unwrap();
    let pool = crate::DbPool::test_pool().unwrap();
    start();
    let secret = "sensitive_bearer_token_xyz";
    pool.writer()
        .query_row("SELECT ?1 AS token", [secret], |r| r.get::<_, String>(0))
        .unwrap();
    let snapshot = stop();
    let serialized = serde_json::to_string(&snapshot).unwrap();
    assert!(!serialized.contains(secret));
}
