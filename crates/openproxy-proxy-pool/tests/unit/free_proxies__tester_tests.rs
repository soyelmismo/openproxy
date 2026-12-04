use super::*;

/// Audit H-2: the probe target must be revalidated at every use. The
/// literal-IP and scheme cases are synchronous and fully covered here;
/// the DNS path is exercised by the server's adversarial tests.
#[tokio::test]
async fn validate_probe_url_rejects_private_and_non_http_targets() {
    // Private / reserved literals: the whole point of the check.
    for bad in [
        "http://127.0.0.1:8787/trace",
        "http://10.0.0.5/trace",
        "http://192.168.1.10/trace",
        "http://169.254.169.254/latest/meta-data",
        "http://[::1]/trace",
        "http://[fd00::1]/trace",
        "http://0.0.0.0/trace",
    ] {
        let err = validate_public_http_url(bad).await.expect_err(bad);
        assert!(
            err.contains("private/reserved"),
            "{bad}: unexpected reason: {err}"
        );
    }
    // Scheme / shape.
    assert!(validate_public_http_url("").await.is_err());
    assert!(
        validate_public_http_url("ftp://cloudflare.com/trace")
            .await
            .is_err()
    );
    assert!(validate_public_http_url("not a url").await.is_err());
    // A public literal is fine.
    validate_public_http_url("https://1.1.1.1/cdn-cgi/trace")
        .await
        .expect("public literal must pass");
}

#[test]
fn changed_credentials_invalidate_health_and_inflight_results() {
    let pool =
        openproxy_db::conn::DbPool::test_pool_with_prefix("proxy-config-change").expect("test db");
    let mut conn = pool.writer();
    let row = super::super::crud::add_custom_proxy(
        &conn,
        "proxy.example",
        1080,
        "socks5",
        None,
        Some("user"),
        Some("old"),
    )
    .expect("fixture");
    super::super::crud::update_proxy_status(&conn, &row.id, "alive", Some(120)).expect("alive");
    let stale = fetch_proxy_test_target(&conn, &row.id).expect("snapshot");
    let current = super::super::crud::add_custom_proxy(
        &conn,
        "proxy.example",
        1080,
        "socks5",
        None,
        Some("user"),
        Some("new"),
    )
    .expect("updated");
    assert_eq!(current.status, "unknown");
    assert!(current.latency_ms.is_none());
    assert!(current.last_validated.is_none());
    execute_proxy_batch_update(&mut conn, &[(stale, Ok(120))]).expect("write");
    let fresh = fetch_proxy_test_target(&conn, &row.id).expect("snapshot");
    assert_eq!(fresh.status.as_ref(), "unknown");
    execute_proxy_batch_update(&mut conn, &[(fresh, Ok(80))]).expect("write");
    let current = get_proxy(&conn, &row.id).expect("read").expect("proxy");
    assert_eq!(current.status, "alive");
    assert_eq!(current.latency_ms, Some(80));
}

#[test]
fn test_probe_request_sets_connection_close() {
    let req = build_probe_request(
        "http://example.com/generate_204",
        "http://1.2.3.4:8080".to_string(),
    );
    assert_eq!(req.proxy.as_deref(), Some("http://1.2.3.4:8080"));
    assert_eq!(
        req.headers.get(http::header::CONNECTION),
        Some(&http::HeaderValue::from_static("close"))
    );
}

#[test]
fn test_fetch_background_test_proxies_with_limit() {
    let pool = openproxy_db::conn::DbPool::test_pool_with_prefix("openproxy-test-candidate-limit")
        .expect("test pool");
    let conn = pool.writer();

    for i in 0..15 {
        conn.execute(
            "INSERT INTO free_proxies (id, source, host, port, type, status, priority)
             VALUES (?1, 'custom', ?2, ?3, 'http', 'unknown', ?4)",
            rusqlite::params![
                format!("proxy-{i}"),
                format!("10.0.0.{i}"),
                8000 + i as u16,
                i as i64,
            ],
        )
        .expect("insert proxy");
    }

    let candidates = fetch_background_test_proxies_with_limit(&conn, 5);
    assert_eq!(candidates.len(), 5);
    assert_eq!(&*candidates[0].id, "proxy-14");
    assert_eq!(&*candidates[1].id, "proxy-13");

    let candidates_10 = fetch_background_test_proxies_with_limit(&conn, 10);
    assert_eq!(candidates_10.len(), 10);
    assert_eq!(CANDIDATE_BATCH_LIMIT, 100);
}

#[test]
fn test_fetch_background_test_proxies_pagination_over_150_rows() {
    let pool = openproxy_db::conn::DbPool::test_pool_with_prefix(
        "openproxy-test-candidate-150-pagination",
    )
    .expect("test pool");
    let conn = pool.writer();

    for i in 0..165 {
        let status = match i % 3 {
            0 => "unknown",
            1 => "alive",
            _ => "dead",
        };
        conn.execute(
            "INSERT INTO free_proxies (id, source, host, port, type, status, priority)
             VALUES (?1, 'custom', ?2, ?3, 'http', ?4, ?5)",
            rusqlite::params![
                format!("proxy-{i:03}"),
                format!("10.0.0.{}", i % 250),
                8000 + (i as u16),
                status,
                i as i64,
            ],
        )
        .expect("insert proxy");
    }

    let total_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM free_proxies", [], |r| r.get(0))
        .expect("count");
    assert_eq!(
        total_count, 165,
        "Total inserted candidate rows must be 165 (>150)"
    );

    let candidates = fetch_background_test_proxies_with_limit(&conn, CANDIDATE_BATCH_LIMIT);
    assert_eq!(
        candidates.len(),
        100,
        "fetch_background_test_proxies must return exactly 100 rows when >150 exist"
    );

    // De 165 items: los 55 primeros deben quedar unknown.
    for item in &candidates[0..55] {
        let id = &*item.id;
        let status: String = conn
            .query_row("SELECT status FROM free_proxies WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .expect("status");
        assert_eq!(status, "unknown");
    }
    for item in &candidates[55..100] {
        let id = &*item.id;
        let status: String = conn
            .query_row("SELECT status FROM free_proxies WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .expect("status");
        assert_eq!(status, "alive");
    }
}

#[tokio::test]
async fn test_concurrent_writer_stress_from_tester_sync_and_runner() {
    let pool = std::sync::Arc::new(
        openproxy_db::conn::DbPool::test_pool_with_prefix("openproxy-test-writer-stress")
            .expect("test pool"),
    );

    {
        let conn = pool.writer();
        for i in 0..50 {
            conn.execute(
                "INSERT INTO free_proxies (id, source, host, port, type, status, priority)
                 VALUES (?1, 'init', ?2, ?3, 'http', 'unknown', ?4)",
                rusqlite::params![
                    format!("proxy-stress-{i}"),
                    format!("192.168.1.{i}"),
                    9000 + i as u16,
                    i as i64,
                ],
            )
            .expect("insert proxy");
        }
        conn.execute(
            "INSERT OR IGNORE INTO providers (id, name, format) VALUES ('test-provider', 'Test', 'openai')",
            [],
        )
        .expect("insert provider");
    }

    let mut tasks = Vec::new();

    // Patrón de tester.rs: batch update en spawn_blocking con writer()
    for t in 0..10 {
        let pool = std::sync::Arc::clone(&pool);
        tasks.push(tokio::spawn(async move {
            for iter in 0..5 {
                let pool_clone = std::sync::Arc::clone(&pool);
                tokio::task::spawn_blocking(move || {
                    let mut w = pool_clone.writer();
                    let first = fetch_proxy_test_target(
                        &w,
                        &format!("proxy-stress-{}", (t * 5 + iter) % 50),
                    )
                    .expect("candidate");
                    let second = fetch_proxy_test_target(
                        &w,
                        &format!("proxy-stress-{}", (t * 5 + iter + 1) % 50),
                    )
                    .expect("candidate");
                    let batch = [
                        (first, Ok(150 + iter as i64)),
                        (second, Err(ProbeFailure::Timeout)),
                    ];
                    execute_proxy_batch_update(&mut w, &batch).expect("tester batch update");
                })
                .await
                .expect("join spawn_blocking");
            }
        }));
    }

    // Patrón de sync.rs: inserción de sources y upsert_scraped_proxies en spawn_blocking con writer()
    for s in 0..10 {
        let pool = std::sync::Arc::clone(&pool);
        tasks.push(tokio::spawn(async move {
            for iter in 0..5 {
                let source_id = format!("source-{s}-{iter}");
                let scraped = vec![crate::free_proxies::models::ScrapedProxy {
                    source: source_id.clone(),
                    host: format!("10.20.{s}.{iter}"),
                    port: 8080 + iter as u16,
                    r#type: "http".to_string(),
                    country_code: Some("US".to_string()),
                    username: None,
                    password: None,
                    priority: 5,
                }];
                let pool_clone = std::sync::Arc::clone(&pool);
                tokio::task::spawn_blocking(move || {
                    let mut w = pool_clone.writer();
                    let _ = w.execute(
                        "INSERT OR IGNORE INTO proxy_sources (id, name, url, active, is_builtin) VALUES (?1, ?2, 'http://test.com', 1, 0)",
                        rusqlite::params![source_id, source_id],
                    );
                    let _ = crate::free_proxies::sources::list_proxy_sources(&w);
                    crate::free_proxies::crud::upsert_scraped_proxies(&mut w, &scraped)
                        .expect("upsert scraped proxies");
                })
                .await
                .expect("join spawn_blocking");
            }
        }));
    }

    // Patrón de runner.rs: notifications y auto-activación en spawn_blocking con writer()
    for r in 0..10 {
        let pool = std::sync::Arc::clone(&pool);
        tasks.push(tokio::spawn(async move {
            for iter in 0..5 {
                let err_msg = format!("discovery failed on runner {r} iter {iter}");
                let pool_clone = std::sync::Arc::clone(&pool);
                tokio::task::spawn_blocking(move || {
                    let notif_conn = pool_clone.writer();
                    let _ = crate::notifications::record_system(
                        &notif_conn,
                        crate::notifications::CODE_DISCOVERY_FAILED,
                        &err_msg,
                        Some("test-provider"),
                        None,
                    );
                })
                .await
                .expect("join spawn_blocking");

                let pool_clone = std::sync::Arc::clone(&pool);
                tokio::task::spawn_blocking(move || {
                    let aa_conn = pool_clone.writer();
                    let provider_id = openproxy_types::ids::ProviderId("test-provider".to_string());
                    let _ = crate::models::apply_auto_activation_with_retry(
                        &aa_conn,
                        &provider_id,
                        Some("gpt"),
                    );
                })
                .await
                .expect("join spawn_blocking");
            }
        }));
    }

    // Lectores concurrentes: fetch de candidatos y conteos con reader()
    for _ in 0..10 {
        let pool = std::sync::Arc::clone(&pool);
        tasks.push(tokio::spawn(async move {
            for _ in 0..10 {
                let pool_clone = std::sync::Arc::clone(&pool);
                tokio::task::spawn_blocking(move || {
                    let r = pool_clone.reader();
                    let candidates =
                        fetch_background_test_proxies_with_limit(&r, CANDIDATE_BATCH_LIMIT);
                    assert!(candidates.len() <= CANDIDATE_BATCH_LIMIT);
                    let count: i64 = r
                        .query_row("SELECT COUNT(*) FROM free_proxies", [], |row| row.get(0))
                        .expect("count query");
                    assert!(count >= 50);
                })
                .await
                .expect("join spawn_blocking");
            }
        }));
    }

    // Espera las 40 tareas con timeout para detectar deadlocks al instante
    let timeout_res = tokio::time::timeout(
        std::time::Duration::from_secs(15),
        futures::future::try_join_all(tasks),
    )
    .await;

    assert!(
        timeout_res.is_ok(),
        "Concurrent writer stress test timed out! Possible deadlock or connection leak."
    );
    let results = timeout_res.unwrap();
    assert!(
        results.is_ok(),
        "Task failed in concurrent stress test: {results:?}"
    );

    // Sin fugas: writer y readers deben acquiredse al instante
    let writer_guard = pool.try_writer_for(std::time::Duration::from_millis(200));
    assert!(
        writer_guard.is_some(),
        "Writer lock must be instantly acquirable after stress test (no connection leaks)"
    );
    drop(writer_guard);

    let reader_guard = pool.try_reader_for(std::time::Duration::from_millis(200));
    assert!(
        reader_guard.is_some(),
        "Reader lock must be instantly acquirable after stress test (no connection leaks)"
    );
    drop(reader_guard);

    // El pool de readers no debe crecer (sin agotamiento): la cantidad
    // automática es acotada, y el test la verifica acotada en vez de fijarla.
    assert!(
        (2..=8).contains(&pool.reader_count()),
        "Reader pool must stay bounded without leaking connections"
    );
    assert!(
        pool.reader_count() >= 2,
        "At least two readers are required"
    );
    let r0 = pool.reader_guard();
    let r1 = pool.reader_guard();
    let val0: i64 = r0
        .query_row("SELECT 1", [], |r| r.get(0))
        .expect("query r0");
    let val1: i64 = r1
        .query_row("SELECT 1", [], |r| r.get(0))
        .expect("query r1");
    assert_eq!(val0, 1);
    assert_eq!(val1, 1);
    drop(r0);
    drop(r1);

    // Integridad: existen notifications, proxies scrapeados y estados
    let w = pool.writer();
    let notif_count: i64 = w
        .query_row("SELECT COUNT(*) FROM notifications", [], |r| r.get(0))
        .expect("notif count");
    assert!(
        notif_count > 0,
        "System notifications must have been inserted"
    );

    let total_proxies: i64 = w
        .query_row("SELECT COUNT(*) FROM free_proxies", [], |r| r.get(0))
        .expect("proxy count");
    assert!(
        total_proxies >= 50,
        "Proxies must have been inserted and maintained"
    );
}

static TEST_GUARD_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[tokio::test]
async fn test_all_proxies_empty_db_and_guard_lifecycle() {
    let _lock = TEST_GUARD_LOCK.lock().await;
    let pool = std::sync::Arc::new(
        openproxy_db::conn::DbPool::test_pool_with_prefix("openproxy-test-guard-lifecycle")
            .expect("test pool"),
    );

    TESTING_ACTIVE.store(false, std::sync::atomic::Ordering::SeqCst);

    // 1. Empty DB async returns cleanly without contacting network
    test_all_proxies(Arc::clone(&pool)).await;
    assert!(
        !TESTING_ACTIVE.load(std::sync::atomic::Ordering::SeqCst),
        "Guard must be dropped and TESTING_ACTIVE reset to false after empty DB pass"
    );

    // 2. Duplicate guard behavior: while active, duplicate invocation exits early
    TESTING_ACTIVE.store(true, std::sync::atomic::Ordering::SeqCst);
    test_all_proxies(Arc::clone(&pool)).await;
    assert!(
        TESTING_ACTIVE.load(std::sync::atomic::Ordering::SeqCst),
        "TESTING_ACTIVE remains true as held by initial holder"
    );

    // 3. Drop guard resets state and subsequent pass runs deterministically
    TESTING_ACTIVE.store(false, std::sync::atomic::Ordering::SeqCst);
    test_all_proxies(Arc::clone(&pool)).await;
    assert!(
        !TESTING_ACTIVE.load(std::sync::atomic::Ordering::SeqCst),
        "TESTING_ACTIVE must be false upon successful completion"
    );
}

#[test]
fn test_active_guard_drop_resets_flag() {
    let _lock = TEST_GUARD_LOCK.blocking_lock();
    TESTING_ACTIVE.store(true, std::sync::atomic::Ordering::SeqCst);
    {
        let _guard = ActiveGuard;
        assert!(TESTING_ACTIVE.load(std::sync::atomic::Ordering::SeqCst));
    }
    assert!(
        !TESTING_ACTIVE.load(std::sync::atomic::Ordering::SeqCst),
        "ActiveGuard::drop must reset TESTING_ACTIVE to false"
    );
}

#[test]
fn test_probe_timeout_profiles_and_direct_control_timeout() {
    match probe_timeout_profile(true) {
        TimeoutProfile::Custom(t) => {
            assert_eq!(t.dns_ms, 2000);
            assert_eq!(t.dial_ms, 3500);
            assert_eq!(t.tls_ms, 3500);
            assert_eq!(t.write_ms, 2000);
            assert_eq!(t.headers_ms, 5000);
            assert_eq!(t.total_ms, 6000);
        }
        other => panic!("expected Custom profile for unknown, got {other:?}"),
    }
    match probe_timeout_profile(false) {
        TimeoutProfile::Custom(t) => {
            assert_eq!(t.dns_ms, 2000);
            assert_eq!(t.dial_ms, 4000);
            assert_eq!(t.tls_ms, 4000);
            assert_eq!(t.write_ms, 2000);
            assert_eq!(t.headers_ms, 6000);
            assert_eq!(t.total_ms, 7000);
        }
        other => panic!("expected Custom profile for alive/dead, got {other:?}"),
    }
    match direct_control_timeout_profile() {
        TimeoutProfile::Custom(t) => assert_eq!(t.total_ms, 5000),
        other => panic!("expected Custom profile for direct control, got {other:?}"),
    }
}

#[test]
fn test_dedup_probe_targets_and_retry_target_selection() {
    assert_eq!(
        dedup_probe_targets("https://example.com/204"),
        vec![
            "https://example.com/204",
            "https://www.gstatic.com/generate_204",
            "https://1.1.1.1/cdn-cgi/trace",
        ]
    );
    assert_eq!(
        dedup_probe_targets("https://www.gstatic.com/generate_204"),
        vec![
            "https://www.gstatic.com/generate_204",
            "https://1.1.1.1/cdn-cgi/trace",
        ]
    );
    assert_eq!(
        dedup_probe_targets("https://1.1.1.1/cdn-cgi/trace"),
        vec![
            "https://1.1.1.1/cdn-cgi/trace",
            "https://www.gstatic.com/generate_204",
        ]
    );

    let one = vec!["https://a.example/204".to_string()];
    let three = vec![
        "https://a.example/204".to_string(),
        "https://b.example/204".to_string(),
        "https://c.example/204".to_string(),
    ];

    // Never re-hit targets[0] when only 1 target exists.
    assert_eq!(
        select_retry_target("alive", 0, &ProbeFailure::Status(503), &one),
        None
    );
    assert_eq!(
        select_retry_target("unknown", 0, &ProbeFailure::Timeout, &one),
        None
    );

    // Transient errors retry distinct targets[1] for both unknown and alive.
    for status in ["unknown", "alive", "dead"] {
        for err in [
            ProbeFailure::Status(503),
            ProbeFailure::Timeout,
            ProbeFailure::Transport,
        ] {
            assert_eq!(
                select_retry_target(status, 0, &err, &three),
                Some("https://b.example/204")
            );
        }
    }

    // Alive retries 3rd target on Status(_) after attempt 1; unknown does not.
    assert_eq!(
        select_retry_target("alive", 1, &ProbeFailure::Status(403), &three),
        Some("https://c.example/204")
    );
    assert_eq!(
        select_retry_target("unknown", 1, &ProbeFailure::Status(403), &three),
        None
    );
    assert_eq!(
        select_retry_target("alive", 1, &ProbeFailure::Timeout, &three),
        None
    );

    // Permanent errors never retry.
    for err in [ProbeFailure::Authentication, ProbeFailure::Invalid] {
        assert_eq!(select_retry_target("alive", 0, &err, &three), None);
        assert_eq!(select_retry_target("unknown", 0, &err, &three), None);
    }
}

#[test]
fn test_three_strike_circuit_breaker_recovery_and_permanent_kill() {
    let pool = openproxy_db::conn::DbPool::test_pool_with_prefix("openproxy-test-3-strikes")
        .expect("test pool");
    let mut conn = pool.writer();

    let alive =
        super::super::crud::add_custom_proxy(&conn, "1.2.3.4", 8080, "http", None, None, None)
            .expect("add alive");
    super::super::crud::update_proxy_status(&conn, &alive.id, "alive", Some(120)).expect("alive");

    let read_meta = |c: &Connection, id: &str| -> (String, Option<i64>, i64, Option<String>) {
        c.query_row(
            "SELECT status, latency_ms, consecutive_failures, last_error FROM free_proxies WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .expect("read proxy meta")
    };

    // Strike 1 (transient): survives as alive with previous latency preserved.
    let c1 = fetch_proxy_test_target(&conn, &alive.id).expect("c1");
    execute_proxy_batch_update(&mut conn, &[(c1, Err(ProbeFailure::Timeout))]).expect("strike 1");
    assert_eq!(
        read_meta(&conn, &alive.id),
        ("alive".into(), Some(120), 1, Some("timeout".into()))
    );

    // Strike 2 (transient): still survives as alive with previous latency preserved.
    let c2 = fetch_proxy_test_target(&conn, &alive.id).expect("c2");
    execute_proxy_batch_update(&mut conn, &[(c2, Err(ProbeFailure::Status(503)))])
        .expect("strike 2");
    assert_eq!(
        read_meta(&conn, &alive.id),
        (
            "alive".into(),
            Some(120),
            2,
            Some("target_status:503".into())
        )
    );

    // Recovery resets consecutive_failures and last_error.
    let c_rec = fetch_proxy_test_target(&conn, &alive.id).expect("c_rec");
    execute_proxy_batch_update(&mut conn, &[(c_rec, Ok(85))]).expect("recover");
    assert_eq!(
        read_meta(&conn, &alive.id),
        ("alive".into(), Some(85), 0, None)
    );

    // 3 consecutive transient strikes kill on strike 3.
    for (strike, err) in [
        (1, ProbeFailure::Timeout),
        (2, ProbeFailure::Transport),
        (3, ProbeFailure::Status(502)),
    ] {
        let cand = fetch_proxy_test_target(&conn, &alive.id).expect("cand");
        execute_proxy_batch_update(&mut conn, &[(cand, Err(err))]).expect("apply strike");
        let (st, lat, fails, _) = read_meta(&conn, &alive.id);
        assert_eq!(fails, strike);
        if strike < openproxy_db::free_proxies::CONSECUTIVE_FAILURES_TO_KILL {
            assert_eq!(st, "alive");
            assert_eq!(lat, Some(85));
        } else {
            assert_eq!(st, "dead");
            assert_eq!(lat, None);
        }
    }

    // Permanent errors kill alive proxies immediately on strike 1.
    for (host, err) in [
        ("1.2.3.5", ProbeFailure::Authentication),
        ("1.2.3.6", ProbeFailure::Invalid),
    ] {
        let p = super::super::crud::add_custom_proxy(&conn, host, 8080, "http", None, None, None)
            .expect("add");
        super::super::crud::update_proxy_status(&conn, &p.id, "alive", Some(100)).expect("alive");
        let cand = fetch_proxy_test_target(&conn, &p.id).expect("cand");
        execute_proxy_batch_update(&mut conn, &[(cand, Err(err))]).expect("perm kill");
        let (st, lat, fails, last_err) = read_meta(&conn, &p.id);
        assert_eq!((st.as_str(), lat, fails), ("dead", None, 1));
        assert!(last_err.is_some());
    }
}

#[test]
fn test_fetch_background_test_proxies_uses_2h_dead_cutoff() {
    let pool = openproxy_db::conn::DbPool::test_pool_with_prefix("openproxy-test-2h-dead-cutoff")
        .expect("test pool");
    let conn = pool.writer();
    let now = chrono::Utc::now();
    let recent_dead = (now - chrono::Duration::hours(1)).to_rfc3339();
    let stale_dead = (now - chrono::Duration::hours(3)).to_rfc3339();

    conn.execute(
        "INSERT INTO free_proxies (id, source, host, port, type, status, last_validated)
         VALUES ('dead-1h', 'custom', '5.5.5.1', 8080, 'http', 'dead', ?1),
                ('dead-3h', 'custom', '5.5.5.2', 8080, 'http', 'dead', ?2)",
        rusqlite::params![recent_dead, stale_dead],
    )
    .expect("seed dead proxies");

    let ids: Vec<String> = fetch_background_test_proxies_with_limit(&conn, 10)
        .into_iter()
        .map(|c| c.id.into_string())
        .collect();
    assert!(ids.contains(&"dead-3h".to_string()));
    assert!(!ids.contains(&"dead-1h".to_string()));
}

#[tokio::test]
async fn test_report_proxy_failure_applies_three_strikes() {
    let pool = Arc::new(
        openproxy_db::conn::DbPool::test_pool_with_prefix("openproxy-test-crud-3-strikes")
            .expect("test pool"),
    );
    let pid = openproxy_types::ids::ProviderId("p-strikes".to_string());
    let proxy_id = {
        let conn = pool.writer();
        conn.execute(
            "INSERT INTO providers (id, name, format, auth_type, base_url, use_proxies, proxy_rotation_mode)
             VALUES (?1, 'P', 'openai', 'bearer', 'https://api.example.com', 1, 'provider')",
            [pid.as_str()],
        )
        .expect("insert provider");
        let p =
            super::super::crud::add_custom_proxy(&conn, "9.9.9.1", 8080, "http", None, None, None)
                .expect("add proxy");
        super::super::crud::update_proxy_status(&conn, &p.id, "alive", Some(90)).expect("alive");
        p.id
    };

    for strike in 1..=openproxy_db::free_proxies::CONSECUTIVE_FAILURES_TO_KILL {
        {
            let conn = pool.writer();
            openproxy_db::providers::update_current_proxy(&conn, &pid, Some(&proxy_id))
                .expect("bind proxy");
        }
        let reported = super::super::crud::report_proxy_failure(&pool, &pid, None, true)
            .await
            .expect("report failure");
        assert!(reported);

        let conn = pool.reader();
        let (status, fails): (String, i64) = conn
            .query_row(
                "SELECT status, consecutive_failures FROM free_proxies WHERE id = ?1",
                [&proxy_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .expect("read status");
        assert_eq!(fails, strike);
        if strike < openproxy_db::free_proxies::CONSECUTIVE_FAILURES_TO_KILL {
            assert_eq!(status, "alive");
        } else {
            assert_eq!(status, "dead");
        }
    }
}

#[test]
fn test_probe_transient_failure_respects_concurrent_runtime_strikes() {
    let pool =
        openproxy_db::conn::DbPool::test_pool_with_prefix("openproxy-test-concurrent-strikes")
            .expect("test pool");
    let mut conn = pool.writer();
    let p = super::super::crud::add_custom_proxy(&conn, "7.7.7.1", 8080, "http", None, None, None)
        .expect("add");
    super::super::crud::update_proxy_status(&conn, &p.id, "alive", Some(110)).expect("alive");

    // Snapshot taken before concurrent runtime failures occur during the probe.
    let cand = fetch_proxy_test_target(&conn, &p.id).expect("snapshot");

    // Two runtime strikes arrive while probe is in flight (status stays alive, last_validated intact).
    assert!(
        !openproxy_db::free_proxies::record_proxy_connect_failure(&conn, &p.id, Some("c1"))
            .expect("s1")
    );
    assert!(
        !openproxy_db::free_proxies::record_proxy_connect_failure(&conn, &p.id, Some("c2"))
            .expect("s2")
    );

    // Probe fails transiently: atomic SQL increment must reach strike 3 -> dead, latency_ms = NULL.
    execute_proxy_batch_update(&mut conn, &[(cand, Err(ProbeFailure::Timeout))]).expect("apply");
    let (status, latency, fails, last_err): (String, Option<i64>, i64, Option<String>) = conn
        .query_row(
            "SELECT status, latency_ms, consecutive_failures, last_error FROM free_proxies WHERE id = ?1",
            [&p.id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .expect("read");
    assert_eq!((status.as_str(), latency, fails), ("dead", None, 3));
    assert_eq!(last_err.as_deref(), Some("timeout"));
}
