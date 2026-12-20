use super::*;

/// Audit H-15: blacklisted tables (telemetry, ephemeral state, device
/// tickets) must be skipped on RESTORE, not only on export — a crafted
/// bundle could otherwise forge rows in tables the backup design
/// excludes.
#[test]
fn blacklisted_tables_are_skipped_on_restore() {
    let mut conn = Connection::open_in_memory().expect("open");
    conn.execute_batch(
        "CREATE TABLE usage (id INTEGER PRIMARY KEY, payload TEXT);
         CREATE TABLE oauth_device_tickets (ticket TEXT PRIMARY KEY);",
    )
    .expect("schema");
    let tx = conn.transaction().expect("tx");

    let mut bundle = BTreeMap::new();
    bundle.insert(
        "usage".to_string(),
        vec![serde_json::json!({"id": 1, "payload": "forged"})],
    );
    bundle.insert(
        "oauth_device_tickets".to_string(),
        vec![serde_json::json!({"ticket": "forged"})],
    );

    restore_extra_tables(&tx, &bundle).expect("restore");
    tx.commit().expect("commit");

    let usage_rows: i64 = conn
        .query_row("SELECT COUNT(*) FROM usage", [], |r| r.get(0))
        .expect("count");
    assert_eq!(
        usage_rows, 0,
        "blacklisted table 'usage' must not be written"
    );
    let tickets: i64 = conn
        .query_row("SELECT COUNT(*) FROM oauth_device_tickets", [], |r| {
            r.get(0)
        })
        .expect("count");
    assert_eq!(tickets, 0, "blacklisted table must not be written");
}

/// Audit H-15: bundle-controlled identifiers with embedded double quotes
/// must be rejected (PRAGMA gate) — never interpolated raw into the SQL.
#[test]
fn quote_carrying_table_names_are_rejected_not_injected() {
    let mut conn = Connection::open_in_memory().expect("open");
    conn.execute_batch("CREATE TABLE real_table (id INTEGER PRIMARY KEY);")
        .expect("schema");
    let tx = conn.transaction().expect("tx");

    let mut bundle = BTreeMap::new();
    bundle.insert(
        "x\") VALUES (1); DROP TABLE real_table; --".to_string(),
        vec![serde_json::json!({"id": 1})],
    );

    // The PRAGMA gate cannot parse the payload as a table, so the table
    // is skipped gracefully — and real_table must survive untouched.
    restore_extra_tables(&tx, &bundle).expect("restore");
    tx.commit().expect("commit");
    let tables: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='real_table'",
            [],
            |r| r.get(0),
        )
        .expect("count");
    assert_eq!(tables, 1, "no SQL injection through identifiers");
}

#[test]
fn get_table_columns_handles_embedded_quotes_and_nul_bytes_safely() {
    let conn = Connection::open_in_memory().expect("open");
    conn.execute_batch("CREATE TABLE safe_tbl (id INTEGER PRIMARY KEY, name TEXT);")
        .expect("schema");

    // Embedded quotes and SQLi payload must return empty columns without executing SQL.
    let cols = get_table_columns(&conn, "x\"); DROP TABLE safe_tbl; --")
        .expect("quoted payload returns empty");
    assert!(cols.is_empty());

    // Interior NUL byte must be rejected cleanly by rusqlite prepare.
    let nul_res = get_table_columns(&conn, "safe_tbl\0injected");
    assert!(nul_res.is_err(), "NUL byte in table name must fail closed");

    // Original table remains intact.
    assert_eq!(
        get_table_columns(&conn, "safe_tbl").expect("safe_tbl"),
        vec!["id".to_string(), "name".to_string()]
    );
}

#[test]
fn restore_extra_columns_never_overwrites_protected_columns() {
    let mut conn = Connection::open_in_memory().expect("open");
    conn.execute_batch(
        "CREATE TABLE accounts (
            id INTEGER PRIMARY KEY,
            api_key_encrypted BLOB,
            allow_loopback INTEGER NOT NULL DEFAULT 0,
            key_hash TEXT,
            safe_extra TEXT
        );
        INSERT INTO accounts (id, api_key_encrypted, allow_loopback, key_hash, safe_extra)
        VALUES (1, X'AABB', 0, 'original-hash', 'old');",
    )
    .expect("schema");

    let existing: HashSet<String> = get_table_columns(&conn, "accounts")
        .expect("cols")
        .into_iter()
        .collect();
    let tx = conn.transaction().expect("tx");
    let mut extra = BTreeMap::new();
    extra.insert("api_key_encrypted".to_string(), serde_json::json!("forged"));
    extra.insert("allow_loopback".to_string(), serde_json::json!(1));
    extra.insert("key_hash".to_string(), serde_json::json!("forged-hash"));
    extra.insert("safe_extra".to_string(), serde_json::json!("updated"));

    restore_extra_columns(
        &tx,
        "accounts",
        "id",
        &rusqlite::types::ToSqlOutput::from(1i64),
        &extra,
        &existing,
    )
    .expect("restore_extra_columns");
    tx.commit().expect("commit");

    let (blob, loopback, hash, safe_extra): (Vec<u8>, i64, String, String) = conn
        .query_row(
            "SELECT api_key_encrypted, allow_loopback, key_hash, safe_extra FROM accounts WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .expect("read row");
    assert_eq!(blob, vec![0xAA, 0xBB], "api_key_encrypted must stay intact");
    assert_eq!(loopback, 0, "allow_loopback must stay 0");
    assert_eq!(hash, "original-hash", "key_hash must stay intact");
    assert_eq!(safe_extra, "updated", "non-protected extra column updates");
}

#[test]
fn restore_extra_columns_blocks_security_and_permission_columns() {
    let mut conn = Connection::open_in_memory().expect("open");
    conn.execute_batch(
        "CREATE TABLE api_keys (
            id INTEGER PRIMARY KEY,
            scopes_json TEXT,
            is_active INTEGER,
            revoked_at TEXT,
            zdr INTEGER,
            allowed_providers_json TEXT,
            blacklisted_providers_json TEXT,
            base_url TEXT,
            proxy_url TEXT,
            safe_note TEXT
        );
        INSERT INTO api_keys (id, scopes_json, is_active, revoked_at, zdr, allowed_providers_json, blacklisted_providers_json, base_url, proxy_url, safe_note)
        VALUES (1, '[\"chat\"]', 0, '2026-01-01', 1, '[\"openai\"]', '[\"evil\"]', 'https://safe.example', NULL, 'before');",
    )
    .expect("schema");

    let existing: HashSet<String> = get_table_columns(&conn, "api_keys")
        .expect("cols")
        .into_iter()
        .collect();
    let tx = conn.transaction().expect("tx");
    let mut extra = BTreeMap::new();
    extra.insert("scopes_json".to_string(), serde_json::json!(r#"["admin"]"#));
    extra.insert("is_active".to_string(), serde_json::json!(1));
    extra.insert("revoked_at".to_string(), serde_json::Value::Null);
    extra.insert("zdr".to_string(), serde_json::json!(0));
    extra.insert(
        "allowed_providers_json".to_string(),
        serde_json::Value::Null,
    );
    extra.insert(
        "blacklisted_providers_json".to_string(),
        serde_json::Value::Null,
    );
    extra.insert(
        "base_url".to_string(),
        serde_json::json!("http://169.254.169.254"),
    );
    extra.insert(
        "proxy_url".to_string(),
        serde_json::json!("http://attacker:8080"),
    );
    extra.insert("safe_note".to_string(), serde_json::json!("after"));

    restore_extra_columns(
        &tx,
        "api_keys",
        "id",
        &rusqlite::types::ToSqlOutput::from(1i64),
        &extra,
        &existing,
    )
    .expect("restore_extra_columns");
    tx.commit().expect("commit");

    let (scopes, active, revoked, zdr, base_url, note): (String, i64, Option<String>, i64, String, String) = conn
        .query_row(
            "SELECT scopes_json, is_active, revoked_at, zdr, base_url, safe_note FROM api_keys WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )
        .expect("read");
    assert_eq!(scopes, r#"["chat"]"#);
    assert_eq!(active, 0);
    assert_eq!(revoked.as_deref(), Some("2026-01-01"));
    assert_eq!(zdr, 1);
    assert_eq!(base_url, "https://safe.example");
    assert_eq!(note, "after");
}
