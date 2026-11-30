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
