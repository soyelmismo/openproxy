use super::*;
use rusqlite::Connection;

fn fresh_db() -> Connection {
    crate::testing::open_in_memory()
}

#[test]
fn test_provider_proxy_cooldown_persistence_and_isolation() {
    let conn = fresh_db();
    conn.execute(
        "INSERT INTO providers (id, name, base_url, auth_type, format) \
         VALUES ('opencode-zen', 'Zen', 'https://example.com', 'none', 'openai'), \
                ('cline', 'Cline', 'https://example.com', 'none', 'openai')",
        [],
    )
    .unwrap();

    conn.execute(
        "INSERT INTO free_proxies (id, source, host, port, type, status) \
         VALUES ('proxy-1', 'test', '1.1.1.1', 8080, 'http', 'alive')",
        [],
    )
    .unwrap();

    assert!(!is_provider_proxy_in_cooldown(
        &conn,
        "opencode-zen",
        "proxy-1"
    ));
    assert!(!is_provider_proxy_in_cooldown(&conn, "cline", "proxy-1"));

    // Put proxy-1 in cooldown for opencode-zen only
    add_provider_proxy_cooldown(
        &conn,
        "opencode-zen",
        "proxy-1",
        std::time::Duration::from_mins(15),
    )
    .unwrap();

    // opencode-zen is in cooldown, cline is NOT
    assert!(is_provider_proxy_in_cooldown(
        &conn,
        "opencode-zen",
        "proxy-1"
    ));
    assert!(!is_provider_proxy_in_cooldown(&conn, "cline", "proxy-1"));

    // Cascade delete on proxy removal
    conn.execute("DELETE FROM free_proxies WHERE id = 'proxy-1'", [])
        .unwrap();

    assert!(!is_provider_proxy_in_cooldown(
        &conn,
        "opencode-zen",
        "proxy-1"
    ));
}
