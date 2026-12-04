use super::*;

pub(in crate::handlers::admin) async fn create_test_state()
-> (AppState, openproxy_db::testing::TempDir) {
    let temp_dir = openproxy_db::testing::TempDir::new("openproxy-proxies-test").expect("mkdir");
    let pool = std::sync::Arc::new(
        openproxy_db::DbPool::open(&temp_dir.path().join("test.db")).expect("open pool"),
    );
    {
        let mut w = pool.writer();
        openproxy_db::migrations::run(&mut w).expect("migrations");
    }
    let mk = openproxy_db::secrets::MasterKey::generate().unwrap();
    let adapters = std::sync::Arc::new(parking_lot::RwLock::new(std::sync::Arc::new(
        openproxy_adapters::adapters::builtin_adapters(),
    )));
    let state = AppState::for_test(
        openproxy_core::AppConfig::default(),
        pool,
        std::sync::Arc::new(mk),
        adapters,
    );
    (state, temp_dir)
}

#[tokio::test]
async fn failed_dns_in_create_custom_proxy_does_not_block_sqlite_writer() {
    let (state, _temp_dir) = create_test_state().await;

    // Verify writer is free before call
    assert!(
        state
            .db_pool()
            .try_writer_for(std::time::Duration::from_millis(50))
            .is_some()
    );

    let input = CreateCustomProxyInput {
        host: "invalid.domain.that.does.not.exist.test.123456789".to_string(),
        port: 9999,
        r#type: "socks5".to_string(),
        country_code: None,
        username: None,
        password: None,
    };

    // Call create_custom_proxy which will fail at DNS lookup
    let res = create_custom_proxy(State(state.clone()), Json(input)).await;
    assert!(res.is_err(), "should fail DNS validation");

    // Verify writer lock was never held or locked by create_custom_proxy and is acquirable
    let writer_guard = state
        .db_pool()
        .try_writer_for(std::time::Duration::from_millis(1500));
    assert!(
        writer_guard.is_some(),
        "writer lock must be free immediately after DNS failure"
    );
}

#[tokio::test]
async fn failed_dns_in_update_proxy_test_url_does_not_block_sqlite_writer() {
    let (state, _temp_dir) = create_test_state().await;

    let input = UpdateProxyTestUrlInput {
        proxy_test_url: "http://invalid.domain.that.does.not.exist.test.123456789:9999".to_string(),
    };

    let res = update_proxy_test_url(State(state.clone()), Json(input)).await;
    assert!(res.is_err(), "should fail DNS validation");

    // Verify writer lock was never held or locked and is acquirable
    let writer_guard = state
        .db_pool()
        .try_writer_for(std::time::Duration::from_millis(1500));
    assert!(
        writer_guard.is_some(),
        "writer lock must be free immediately after DNS failure"
    );
}

#[tokio::test]
async fn create_custom_proxy_persists_when_valid() {
    let (state, _temp_dir) = create_test_state().await;

    // Using a valid public IP skips DNS lookup and tests persistence path
    let input = CreateCustomProxyInput {
        host: "8.8.8.8".to_string(),
        port: 1080,
        r#type: "socks5".to_string(),
        country_code: Some("US".to_string()),
        username: None,
        password: None,
    };

    let res = create_custom_proxy(State(state.clone()), Json(input)).await;
    assert!(
        res.is_ok(),
        "valid proxy should persist cleanly: {:?}",
        res.err()
    );
    let proxy = res.unwrap().0;
    assert_eq!(proxy.host, "8.8.8.8");
    assert_eq!(proxy.port, 1080);
}

#[tokio::test]
async fn stress_test_dns_failure_does_not_starve_sqlite_reads_or_writes() {
    let (state, _temp_dir) = create_test_state().await;
    let pool = std::sync::Arc::clone(state.db_pool());

    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let write_count = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
    let read_count = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));

    let stop_clone = std::sync::Arc::clone(&stop);
    let pool_clone = std::sync::Arc::clone(&pool);
    let write_count_clone = std::sync::Arc::clone(&write_count);
    let writer_handle = tokio::spawn(async move {
        while !stop_clone.load(std::sync::atomic::Ordering::Relaxed) {
            let start = std::time::Instant::now();
            let pool = std::sync::Arc::clone(&pool_clone);
            let res = pool
                .spawn_write(|conn| {
                    conn.execute(
                        "INSERT OR REPLACE INTO app_config (key, value, updated_at) VALUES ('test_key', 'test_val', 1)",
                        [],
                    )
                    .map_err(|e| openproxy_types::CoreError::Database {
                        message: e.to_string(),
                        source: None,
                    })
                })
                .await;
            assert!(res.is_ok(), "SQLite write failed");
            assert!(
                start.elapsed() < std::time::Duration::from_millis(1500),
                "SQLite write was delayed: {:?}",
                start.elapsed()
            );
            write_count_clone.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
    });

    let stop_clone = std::sync::Arc::clone(&stop);
    let pool_clone = std::sync::Arc::clone(&pool);
    let read_count_clone = std::sync::Arc::clone(&read_count);
    let reader_handle = tokio::spawn(async move {
        while !stop_clone.load(std::sync::atomic::Ordering::Relaxed) {
            let start = std::time::Instant::now();
            let pool = std::sync::Arc::clone(&pool_clone);
            let res = pool
                .spawn_read(|conn| {
                    let val: String = conn
                        .query_row(
                            "SELECT value FROM app_config WHERE key = 'test_key'",
                            [],
                            |r| r.get(0),
                        )
                        .unwrap_or_else(|_| "default".into());
                    Ok(val)
                })
                .await;
            assert!(res.is_ok(), "SQLite read failed");
            assert!(
                start.elapsed() < std::time::Duration::from_millis(1500),
                "SQLite read was delayed: {:?}",
                start.elapsed()
            );
            read_count_clone.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
    });

    // Fire 20 concurrent admin proxy requests with invalid/failing DNS domains
    let mut dns_tasks = Vec::new();
    for i in 0..20 {
        let state = state.clone();
        dns_tasks.push(tokio::spawn(async move {
            let input = CreateCustomProxyInput {
                host: format!("failing.dns.stress.test.{i}.invalid.corp"),
                port: 8080,
                r#type: "http".to_string(),
                country_code: None,
                username: None,
                password: None,
            };
            let res = create_custom_proxy(State(state), Json(input)).await;
            assert!(res.is_err(), "DNS resolution must fail for fake domain");
        }));
    }

    for t in dns_tasks {
        t.await.unwrap();
    }

    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    writer_handle.await.unwrap();
    reader_handle.await.unwrap();

    let writes = write_count.load(std::sync::atomic::Ordering::Relaxed);
    let reads = read_count.load(std::sync::atomic::Ordering::Relaxed);
    assert!(
        writes > 0,
        "must have completed writes during DNS lookup: {writes}"
    );
    assert!(
        reads > 0,
        "must have completed reads during DNS lookup: {reads}"
    );
}

#[tokio::test]
async fn test_proxy_admin_ssrf_blocking_and_ip_edge_cases() {
    let (state, _temp_dir) = create_test_state().await;

    let blocked_hosts = [
        "127.0.0.1",
        "127.0.0.2",
        "localhost",
        "::1",
        "::ffff:127.0.0.1",
        "10.0.0.1",
        "172.16.0.1",
        "192.168.1.1",
        "169.254.169.254",
        "0.0.0.0",
        "fc00::1",
        "fd00::1",
    ];

    for host in blocked_hosts {
        let input = CreateCustomProxyInput {
            host: host.to_string(),
            port: 8080,
            r#type: "http".to_string(),
            country_code: None,
            username: None,
            password: None,
        };
        let res = create_custom_proxy(State(state.clone()), Json(input)).await;
        assert!(
            res.is_err(),
            "Host '{host}' should have been BLOCKED by SSRF protection"
        );
    }
}

#[tokio::test]
async fn test_proxy_test_url_edge_cases() {
    let (state, _temp_dir) = create_test_state().await;

    let invalid_urls = [
        "",                                   // empty
        "not-a-url",                          // no scheme
        "ftp://example.com/test",             // non-http/https
        "file:///etc/passwd",                 // file scheme
        "http:///path-without-host",          // no host
        "http://127.0.0.1:8080/test",         // loopback IPv4
        "http://169.254.169.254/latest/meta", // AWS metadata
        "http://10.1.2.3:8080/test",          // private IPv4
        "http://192.168.0.1/test",            // private IPv4
        "http://localhost:8080/test",         // loopback hostname
    ];

    for url in invalid_urls {
        let input = UpdateProxyTestUrlInput {
            proxy_test_url: url.to_string(),
        };
        let res = update_proxy_test_url(State(state.clone()), Json(input)).await;
        assert!(
            res.is_err(),
            "URL '{url}' must be rejected as invalid or SSRF-blocked"
        );
    }

    // Test IPv6 URL behavior in update_proxy_test_url
    let ipv6_loopback = UpdateProxyTestUrlInput {
        proxy_test_url: "http://[::1]:8080/test".to_string(),
    };
    let res_ipv6_loopback = update_proxy_test_url(State(state.clone()), Json(ipv6_loopback)).await;
    assert!(
        res_ipv6_loopback.is_err(),
        "http://[::1]:8080/test must be rejected"
    );

    // Test valid public IPv4 URL
    let valid_input = UpdateProxyTestUrlInput {
        proxy_test_url: "https://1.1.1.1/generate_204".to_string(),
    };
    let res_valid = update_proxy_test_url(State(state.clone()), Json(valid_input)).await;
    assert!(
        res_valid.is_ok(),
        "https://1.1.1.1/generate_204 should be accepted: {:?}",
        res_valid.err()
    );

    // Test valid public IPv6 URL
    let valid_ipv6 = UpdateProxyTestUrlInput {
        proxy_test_url: "https://[2606:4700:4700::1111]/generate_204".to_string(),
    };
    let res_valid_ipv6 = update_proxy_test_url(State(state.clone()), Json(valid_ipv6)).await;
    assert!(
        res_valid_ipv6.is_ok(),
        "https://[2606:4700:4700::1111]/generate_204 should be accepted: {:?}",
        res_valid_ipv6.err()
    );
}

#[tokio::test]
async fn test_all_proxies_endpoint_rejects_with_503_when_supervisor_closed() {
    let (state, _temp_dir) = create_test_state().await;
    state
        .shutdown_usage_worker()
        .await
        .expect("shutdown usage worker");

    let res = test_all_proxies(State(state)).await;
    assert!(res.is_err(), "test-all must fail when supervisor is closed");
    let err = res.unwrap_err();
    assert_eq!(err.0.http_status(), 503);
}

#[tokio::test]
async fn test_all_proxies_endpoint_returns_started_when_admitted() {
    let (state, _temp_dir) = create_test_state().await;

    let res = test_all_proxies(State(state.clone())).await;
    assert!(res.is_ok(), "test-all must succeed when supervisor is open");
    let json = res.unwrap().0;
    assert_eq!(json.get("status").and_then(|s| s.as_str()), Some("started"));

    state.shutdown_usage_worker().await.expect("shutdown clean");
}

#[tokio::test]
async fn proxy_pool_limit_get_and_put_persist_and_validate() {
    let (state, _temp_dir) = create_test_state().await;
    let initial = get_proxy_pool_limit(DbReader(Arc::clone(state.db_pool())))
        .await
        .unwrap()
        .0;
    assert_eq!(initial["max_free_proxies"], 5000);

    let bad = update_proxy_pool_limit(
        State(state.clone()),
        Json(UpdateProxyPoolLimitInput {
            max_free_proxies: 50,
        }),
    )
    .await;
    assert!(bad.is_err());

    let updated = update_proxy_pool_limit(
        State(state.clone()),
        Json(UpdateProxyPoolLimitInput {
            max_free_proxies: 25_000,
        }),
    )
    .await
    .unwrap()
    .0;
    assert_eq!(updated["max_free_proxies"], 25_000);

    let reloaded = get_proxy_pool_limit(DbReader(Arc::clone(state.db_pool())))
        .await
        .unwrap()
        .0;
    assert_eq!(reloaded["max_free_proxies"], 25_000);
}

#[tokio::test]
async fn proxy_pool_limit_update_prunes_existing_rows_immediately() {
    let (state, _temp_dir) = create_test_state().await;
    let pool = state.db_pool();
    let now = chrono::Utc::now().to_rfc3339();
    pool.spawn_write(move |w| {
        for i in 1..=120 {
            w.execute(
                "INSERT INTO free_proxies (id, source, host, port, type, status, priority, created_at, updated_at) \
                 VALUES (?1, 'custom', ?2, ?3, 'socks5', 'unknown', 0, ?4, ?4)",
                rusqlite::params![format!("limit-{i}"), format!("192.0.2.{i}"), 1080 + i, now],
            )
            .map_err(openproxy_db::error::map_db_error)?;
        }
        Ok(())
    }).await.unwrap();

    let updated = update_proxy_pool_limit(
        State(state.clone()),
        Json(UpdateProxyPoolLimitInput {
            max_free_proxies: 100,
        }),
    )
    .await
    .unwrap()
    .0;
    assert_eq!(updated["max_free_proxies"], 100);

    let count: i64 = pool
        .spawn_read(|w| {
            w.query_row("SELECT COUNT(*) FROM free_proxies", [], |r| r.get(0))
                .map_err(openproxy_db::error::map_db_error)
        })
        .await
        .unwrap();
    assert_eq!(
        count, 100,
        "lowering the limit must prune existing rows immediately"
    );
}
