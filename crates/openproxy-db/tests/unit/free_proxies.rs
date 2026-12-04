use super::*;

#[test]
fn test_format_proxy_url() {
    assert_eq!(
        format_proxy_url("HTTP", "127.0.0.1", 8080, None, None),
        "http://127.0.0.1:8080"
    );
    assert_eq!(
        format_proxy_url("SOCKS5", "proxy.org", 1080, Some("user"), Some("pass")),
        "socks5://user:pass@proxy.org:1080"
    );
}

fn insert_test_source(conn: &Connection, id: &str, name: &str, url: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO proxy_sources (id, name, url, priority) VALUES (?1, ?2, ?3, 0)",
        params![id, name, url],
    )
    .map_err(crate::error::map_db_error)?;
    Ok(())
}

fn get_source_priority(conn: &Connection, id: &str) -> Result<i32> {
    conn.query_row(
        "SELECT priority FROM proxy_sources WHERE id = ?1",
        params![id],
        |row| row.get(0),
    )
    .map_err(crate::error::map_db_error)
}

#[test]
fn test_reorder_proxy_sources() -> Result<()> {
    let mut conn = Connection::open_in_memory().map_err(crate::error::map_db_error)?;
    crate::migrations::run(&mut conn).map_err(crate::error::map_db_error)?;

    insert_test_source(&conn, "src1", "Source 1", "http://a.com")?;
    insert_test_source(&conn, "src2", "Source 2", "http://b.com")?;

    let ids = vec!["src1".to_string(), "src2".to_string()];
    reorder_proxy_sources(&conn, &ids)?;

    assert_eq!(get_source_priority(&conn, "src1")?, 20);
    assert_eq!(get_source_priority(&conn, "src2")?, 10);

    Ok(())
}

struct TestProxySpec<'a> {
    id: &'a str,
    host: &'a str,
    port: i64,
    status: &'a str,
    source: &'a str,
    latency_ms: Option<i64>,
    last_validated: Option<&'a str>,
}

fn insert_test_proxy(conn: &Connection, spec: &TestProxySpec<'_>) -> Result<()> {
    let now = chrono::Utc::now().to_rfc3339();
    conn.execute(
        "INSERT INTO free_proxies (id, host, port, type, status, source, latency_ms, last_validated, created_at, updated_at) \
         VALUES (?1, ?2, ?3, 'http', ?4, ?5, ?6, ?7, ?8, ?8)",
        params![
            spec.id,
            spec.host,
            spec.port,
            spec.status,
            spec.source,
            spec.latency_ms,
            spec.last_validated,
            now
        ],
    )
    .map_err(crate::error::map_db_error)?;
    Ok(())
}

fn read_proxy_failure_state(
    conn: &Connection,
    id: &str,
) -> Result<(String, i64, Option<String>, Option<i64>)> {
    conn.query_row(
        "SELECT status, consecutive_failures, last_error, latency_ms FROM free_proxies WHERE id = ?1",
        params![id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
    )
    .map_err(crate::error::map_db_error)
}

#[test]
fn test_record_proxy_connect_failure_three_strikes_and_alive_reset() -> Result<()> {
    let mut conn = Connection::open_in_memory().map_err(crate::error::map_db_error)?;
    crate::migrations::run(&mut conn).map_err(crate::error::map_db_error)?;

    insert_test_proxy(
        &conn,
        &TestProxySpec {
            id: "p_strike",
            host: "10.0.0.1",
            port: 8080,
            status: "alive",
            source: "scraped",
            latency_ms: Some(120),
            last_validated: None,
        },
    )?;

    // Strike 1: remains alive, consecutive_failures = 1
    assert!(!record_proxy_connect_failure(
        &conn,
        "p_strike",
        Some("connect timeout")
    )?);
    assert_eq!(
        read_proxy_failure_state(&conn, "p_strike")?,
        (
            "alive".to_string(),
            1,
            Some("connect timeout".to_string()),
            Some(120)
        )
    );

    // Strike 2: remains alive, consecutive_failures = 2
    assert!(!record_proxy_connect_failure(
        &conn,
        "p_strike",
        Some("connection reset")
    )?);
    assert_eq!(
        read_proxy_failure_state(&conn, "p_strike")?,
        (
            "alive".to_string(),
            2,
            Some("connection reset".to_string()),
            Some(120)
        )
    );

    // Strike 3: transitions to dead, clears latency_ms, returns true
    assert!(record_proxy_connect_failure(
        &conn,
        "p_strike",
        Some("connection refused")
    )?);
    assert_eq!(
        read_proxy_failure_state(&conn, "p_strike")?,
        (
            "dead".to_string(),
            3,
            Some("connection refused".to_string()),
            None
        )
    );

    // Recovery via update_proxy_status("alive") resets consecutive_failures and last_error
    update_proxy_status(&conn, "p_strike", "alive", None)?;
    assert_eq!(
        read_proxy_failure_state(&conn, "p_strike")?,
        ("alive".to_string(), 0, None, None)
    );

    Ok(())
}

#[test]
fn test_prune_dead_proxies_respects_72h_ttl() -> Result<()> {
    let mut conn = Connection::open_in_memory().map_err(crate::error::map_db_error)?;
    crate::migrations::run(&mut conn).map_err(crate::error::map_db_error)?;

    let ts_25h_ago = (chrono::Utc::now() - chrono::Duration::hours(25)).to_rfc3339();
    let ts_73h_ago = (chrono::Utc::now() - chrono::Duration::hours(73)).to_rfc3339();
    let ts_96h_ago = (chrono::Utc::now() - chrono::Duration::hours(96)).to_rfc3339();

    insert_test_proxy(
        &conn,
        &TestProxySpec {
            id: "p_dead_25h",
            host: "10.0.1.1",
            port: 8080,
            status: "dead",
            source: "scraped",
            latency_ms: None,
            last_validated: Some(&ts_25h_ago),
        },
    )?;
    insert_test_proxy(
        &conn,
        &TestProxySpec {
            id: "p_dead_73h",
            host: "10.0.1.2",
            port: 8080,
            status: "dead",
            source: "scraped",
            latency_ms: None,
            last_validated: Some(&ts_73h_ago),
        },
    )?;
    insert_test_proxy(
        &conn,
        &TestProxySpec {
            id: "p_custom_96h",
            host: "10.0.1.3",
            port: 8080,
            status: "dead",
            source: "custom",
            latency_ms: None,
            last_validated: Some(&ts_96h_ago),
        },
    )?;

    let deleted = prune_dead_proxies(&conn)?;
    assert_eq!(deleted, 1);

    let exists = |id: &str| -> Result<bool> {
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM free_proxies WHERE id = ?1",
                params![id],
                |row| row.get(0),
            )
            .map_err(crate::error::map_db_error)?;
        Ok(count > 0)
    };

    assert!(
        exists("p_dead_25h")?,
        "25h dead proxy must be retained under 72h TTL"
    );
    assert!(
        !exists("p_dead_73h")?,
        "73h non-custom dead proxy must be pruned"
    );
    assert!(
        exists("p_custom_96h")?,
        "custom dead proxy must never be pruned"
    );

    Ok(())
}
