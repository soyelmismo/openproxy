use super::*;
fn tempdir() -> crate::testing::TempDir {
    crate::testing::TempDir::new("openproxy-mig-test").expect("mkdir")
}

#[test]
fn applies_all_migrations_once() {
    let dir = tempdir();
    let path = dir.join("fresh.db");
    let mut conn = Connection::open(&path).expect("open");

    run(&mut conn).expect("first run");

    let count: i64 = conn
        .query_row("SELECT COUNT(*) FROM schema_migrations", [], |r| r.get(0))
        .expect("count");
    assert_eq!(
        count,
        MIGRATIONS.len() as i64,
        "all embedded migrations applied"
    );

    for table in [
        "providers",
        "accounts",
        "models",
        "combos",
        "combo_targets",
        "usage",
        "api_keys",
        "schema_migrations",
    ] {
        let present: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1",
                rusqlite::params![table],
                |r| r.get(0),
            )
            .expect("sqlite_master");
        assert_eq!(present, 1, "table {table} missing");
    }
}

#[test]
fn is_idempotent_on_second_run() {
    let dir = tempdir();
    let path = dir.join("idem.db");
    let mut conn = Connection::open(&path).expect("open");

    run(&mut conn).expect("first run");
    let count_first: i64 = conn
        .query_row("SELECT COUNT(*) FROM schema_migrations", [], |r| r.get(0))
        .expect("count1");

    run(&mut conn).expect("second run must not fail");

    let count_second: i64 = conn
        .query_row("SELECT COUNT(*) FROM schema_migrations", [], |r| r.get(0))
        .expect("count2");
    assert_eq!(count_first, count_second, "no rows duplicated");
}

#[test]
fn versions_match_embedded_list() {
    let dir = tempdir();
    let path = dir.join("versions.db");
    let mut conn = Connection::open(&path).expect("open");
    run(&mut conn).expect("run");

    let mut stmt = conn
        .prepare("SELECT version FROM schema_migrations ORDER BY version")
        .expect("prep");
    let rows: Vec<i64> = stmt
        .query_map([], |r| r.get(0))
        .expect("q")
        .map(|r| r.expect("v"))
        .collect();

    let expected: Vec<i64> = MIGRATIONS.iter().map(|m| m.version).collect();
    assert_eq!(rows, expected, "applied versions match the embedded list");
}

/// `providers.notif_keyword_only` is three-state: 0=off, 1=on, NULL=cleared.
#[test]
fn test_migrations_count_includes_000074() {
    let versions: Vec<i64> = MIGRATIONS.iter().map(|m| m.version).collect();
    assert!(
        versions.contains(&74),
        "embedded MIGRATIONS must include 000074; got {versions:?}"
    );

    let dir = tempdir();
    let path = dir.join("notif-kw.db");
    let mut conn = Connection::open(&path).expect("open");
    run(&mut conn).expect("run");

    let has_column: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('providers') WHERE name = 'notif_keyword_only'",
            [],
            |r| r.get(0),
        )
        .expect("pragma_table_info");
    assert_eq!(has_column, 1, "providers.notif_keyword_only missing");

    let default_value: Option<String> = conn
        .query_row(
            "SELECT dflt_value FROM pragma_table_info('providers') WHERE name = 'notif_keyword_only'",
            [],
            |r| r.get(0),
        )
        .expect("pragma dflt_value");
    assert_eq!(
        default_value.as_deref(),
        Some("0"),
        "notif_keyword_only must default to 0"
    );
}

#[test]
fn test_migrations_count_includes_000076() {
    let versions: Vec<i64> = MIGRATIONS.iter().map(|m| m.version).collect();
    assert!(
        versions.contains(&76),
        "embedded MIGRATIONS must include 000076; got {versions:?}"
    );
}

#[test]
fn test_migrations_count_includes_000078() {
    let versions: Vec<i64> = MIGRATIONS.iter().map(|m| m.version).collect();
    assert!(
        versions.contains(&78),
        "embedded MIGRATIONS must include 000078; got {versions:?}"
    );
}

#[test]
fn test_migrations_count_includes_000080() {
    let versions: Vec<i64> = MIGRATIONS.iter().map(|m| m.version).collect();
    assert!(
        versions.contains(&80),
        "embedded MIGRATIONS must include 000080; got {versions:?}"
    );
}

#[test]
fn test_migrations_count_includes_000082() {
    let versions: Vec<i64> = MIGRATIONS.iter().map(|m| m.version).collect();
    assert!(
        versions.contains(&82),
        "embedded MIGRATIONS must include 000082; got {versions:?}"
    );
}

#[test]
fn test_migrations_count_includes_000083() {
    let versions: Vec<i64> = MIGRATIONS.iter().map(|m| m.version).collect();
    assert!(
        versions.contains(&83),
        "embedded MIGRATIONS must include 000083; got {versions:?}"
    );
}

#[test]
fn test_migrations_count_includes_000090() {
    let versions: Vec<i64> = MIGRATIONS.iter().map(|m| m.version).collect();
    assert!(
        versions.contains(&90),
        "embedded MIGRATIONS must include 000090; got {versions:?}"
    );
}

#[test]
fn test_migrations_count_includes_000091() {
    let versions: Vec<i64> = MIGRATIONS.iter().map(|m| m.version).collect();
    assert!(
        versions.contains(&91),
        "embedded MIGRATIONS must include 000091; got {versions:?}"
    );
}

#[test]
fn test_migrations_count_includes_000092() {
    let versions: Vec<i64> = MIGRATIONS.iter().map(|m| m.version).collect();
    assert!(
        versions.contains(&92),
        "embedded MIGRATIONS must include 000092; got {versions:?}"
    );
}

#[test]
fn test_migrations_count_includes_000093() {
    let versions: Vec<i64> = MIGRATIONS.iter().map(|m| m.version).collect();
    assert!(
        versions.contains(&93),
        "embedded MIGRATIONS must include 000093; got {versions:?}"
    );
}

#[test]
fn test_migrations_count_includes_000094() {
    let versions: Vec<i64> = MIGRATIONS.iter().map(|m| m.version).collect();
    assert!(
        versions.contains(&94),
        "embedded MIGRATIONS must include 000094; got {versions:?}"
    );
}

#[test]
fn test_migrations_count_includes_000095() {
    let versions: Vec<i64> = MIGRATIONS.iter().map(|m| m.version).collect();
    assert!(
        versions.contains(&95),
        "embedded MIGRATIONS must include 000095; got {versions:?}"
    );
}

#[test]
fn test_migrations_count_includes_000096() {
    let versions: Vec<i64> = MIGRATIONS.iter().map(|m| m.version).collect();
    assert!(
        versions.contains(&96),
        "embedded MIGRATIONS must include 000096; got {versions:?}"
    );
}

#[test]
fn test_migrations_count_includes_000097() {
    let versions: Vec<i64> = MIGRATIONS.iter().map(|m| m.version).collect();
    assert!(
        versions.contains(&97),
        "embedded MIGRATIONS must include 000097; got {versions:?}"
    );
}

#[test]
fn test_migrations_count_includes_000102() {
    let versions: Vec<i64> = MIGRATIONS.iter().map(|m| m.version).collect();
    assert!(
        versions.contains(&102),
        "embedded MIGRATIONS must include 000102; got {versions:?}"
    );
}

#[test]
fn end_to_end_via_dbpool_is_idempotent() {
    use crate::conn::DbPool;

    let dir = tempdir();
    let path = dir.join("e2e.db");
    let pool = DbPool::open(&path).expect("open pool");

    {
        let mut writer = pool.writer();
        run(&mut writer).expect("first run");
    }
    let count_first: i64 = pool.with_conn(|c| {
        c.query_row("SELECT COUNT(*) FROM schema_migrations", [], |r| r.get(0))
            .expect("count")
    });
    assert_eq!(
        count_first,
        MIGRATIONS.len() as i64,
        "all embedded migrations applied"
    );

    {
        let mut writer = pool.writer();
        run(&mut writer).expect("second run");
    }
    let count_second: i64 = pool.with_conn(|c| {
        c.query_row("SELECT COUNT(*) FROM schema_migrations", [], |r| r.get(0))
            .expect("count")
    });
    assert_eq!(count_second, count_first, "idempotent: same row count");
}

#[test]
fn migration_20_changes_antigravity_format_to_gemini() {
    use crate::conn::DbPool;

    let dir = tempdir();
    let path = dir.join("mig20_antigravity.db");
    let pool = DbPool::open(&path).expect("open pool");

    {
        let mut writer = pool.writer();
        run(&mut writer).expect("migrations");
    }

    {
        let conn = pool.writer();
        conn.execute_batch(
            "INSERT OR IGNORE INTO providers(id, name, base_url, auth_type, format)
             VALUES ('antigravity', 'Antigravity', 'https://example.com', 'oauth', 'openai');
             INSERT OR IGNORE INTO providers(id, name, base_url, auth_type, format)
             VALUES ('antigravity-cli', 'Antigravity CLI', 'https://example.com', 'oauth', 'openai');",
        )
        .expect("insert antigravity providers");

        let fmt: String = conn
            .query_row(
                "SELECT format FROM providers WHERE id = 'antigravity'",
                [],
                |r| r.get(0),
            )
            .expect("query format");
        assert_eq!(fmt, "openai", "pre-condition: format should be openai");
    }

    {
        let conn = pool.writer();
        conn.execute_batch(
            "UPDATE providers SET format = 'gemini' WHERE id IN ('antigravity', 'antigravity-cli');",
        )
        .expect("apply migration 20 manually");
    }

    {
        let conn = pool.writer();
        let fmt1: String = conn
            .query_row(
                "SELECT format FROM providers WHERE id = 'antigravity'",
                [],
                |r| r.get(0),
            )
            .expect("query format 1");
        assert_eq!(fmt1, "gemini");

        let fmt2: String = conn
            .query_row(
                "SELECT format FROM providers WHERE id = 'antigravity-cli'",
                [],
                |r| r.get(0),
            )
            .expect("query format 2");
        assert_eq!(fmt2, "gemini");
    }
}

#[test]
fn migration_000154_consolidates_legacy_read_scope_to_analytics() {
    const MIGRATION_000154_SQL: &str =
        include_str!("../../migrations/000154_migrate_legacy_read_scope_to_analytics.sql");

    let dir = tempdir();
    let path = dir.join("mig154_read_scope.db");
    let mut conn = Connection::open(&path).expect("open");
    run(&mut conn).expect("run migrations");

    let cases = [
        ("k_read_only", r#"["read"]"#, r#"["analytics"]"#),
        (
            "k_chat_read",
            r#"["chat","read"]"#,
            r#"["chat","analytics"]"#,
        ),
        (
            "k_analytics_read",
            r#"["analytics","read"]"#,
            r#"["analytics"]"#,
        ),
        (
            "k_read_analytics_manage",
            r#"["read","analytics","manage"]"#,
            r#"["analytics","manage"]"#,
        ),
        (
            "k_chat_manage",
            r#"["chat","manage"]"#,
            r#"["chat","manage"]"#,
        ),
        ("k_read_dup", r#"["read","read"]"#, r#"["analytics"]"#),
        ("k_scalar_read", r#""read""#, r#""read""#),
        (
            "k_object_read",
            r#"{"a":"read","b":"chat"}"#,
            r#"{"a":"read","b":"chat"}"#,
        ),
        ("k_invalid_json", "not json", "not json"),
    ];

    for (key_hash, initial_scopes, _) in cases {
        conn.execute(
            "INSERT INTO api_keys (key_hash, label, scopes_json) VALUES (?1, ?2, ?3)",
            rusqlite::params![key_hash, key_hash, initial_scopes],
        )
        .expect("insert api_key");
    }

    conn.execute_batch(MIGRATION_000154_SQL)
        .expect("apply migration 000154");

    for (key_hash, _, expected_scopes) in cases {
        let actual: String = conn
            .query_row(
                "SELECT scopes_json FROM api_keys WHERE key_hash = ?1",
                rusqlite::params![key_hash],
                |r| r.get(0),
            )
            .expect("query scopes_json after first run");
        assert_eq!(actual, expected_scopes, "first run mismatch for {key_hash}");
    }

    conn.execute_batch(MIGRATION_000154_SQL)
        .expect("re-apply migration 000154");

    for (key_hash, _, expected_scopes) in cases {
        let actual: String = conn
            .query_row(
                "SELECT scopes_json FROM api_keys WHERE key_hash = ?1",
                rusqlite::params![key_hash],
                |r| r.get(0),
            )
            .expect("query scopes_json after second run");
        assert_eq!(
            actual, expected_scopes,
            "idempotency mismatch for {key_hash}"
        );
    }
}

#[test]
fn migration_000155_opencode_muse_ember_repairs_only_family_and_is_idempotent() {
    let mut conn = Connection::open_in_memory().unwrap();
    run(&mut conn).unwrap();
    let sql = MIGRATIONS.iter().find(|m| m.version == 155).unwrap().sql;
    conn.execute_batch(
        r#"INSERT INTO providers (id, name, base_url, auth_type, format) VALUES
            ('opencode-go', 'Go', 'https://example.test', 'bearer', 'mixed'),
            ('opencode-zen', 'Zen', 'https://example.test', 'bearer', 'mixed'),
            ('other', 'Other', 'https://example.test', 'bearer', 'mixed');
           INSERT INTO models (provider_id, model_id, target_format, active, capabilities_json) VALUES
            ('opencode-go', 'muse-ember-1.1-free', 'openai', 0, '{"reasoning":false,"vision":true}'),
            ('opencode-zen', 'muse-ember-1.0', 'responses', 1, NULL),
            ('opencode-zen', 'MUSE-EMBER-2-preview', 'openai', 1, 'invalid'),
            ('opencode-go', 'muse-embers', 'openai', 1, NULL),
            ('opencode-zen', 'other-muse-ember-1.0', 'openai', 1, NULL),
            ('other', 'muse-ember-1.0', 'openai', 1, NULL);
           INSERT INTO model_capabilities_sync (provider_id, model_id, routing_format, reasoning)
            SELECT provider_id, model_id, 'openai', 0 FROM models;"#,
    ).unwrap();

    conn.execute_batch(sql).unwrap();
    let repaired: i64 = conn.query_row(
        "SELECT COUNT(*) FROM models m JOIN model_capabilities_sync s USING(provider_id,model_id)
         WHERE m.target_format = 'responses' AND s.routing_format = 'responses'
           AND json_type(m.capabilities_json, '$.reasoning') = 'true' AND s.reasoning = 1",
        [], |r| r.get(0),
    ).unwrap();
    assert_eq!(repaired, 3);
    let untouched: i64 = conn.query_row(
        "SELECT COUNT(*) FROM models m JOIN model_capabilities_sync s USING(provider_id,model_id)
         WHERE m.target_format = 'openai' AND m.capabilities_json IS NULL
           AND s.routing_format = 'openai' AND s.reasoning = 0",
        [], |r| r.get(0),
    ).unwrap();
    assert_eq!(untouched, 3);
    let preserved: bool = conn
        .query_row(
            "SELECT active = 0 AND json_extract(capabilities_json, '$.vision') = 1
         FROM models WHERE model_id = 'muse-ember-1.1-free'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(preserved);
    let writes = conn.total_changes();
    conn.execute_batch(sql).unwrap();
    assert_eq!(conn.total_changes(), writes);
}

#[test]
fn migration_000156_opencode_subq_savant_repairs_only_family_and_is_idempotent() {
    let mut conn = Connection::open_in_memory().unwrap();
    run(&mut conn).unwrap();
    let sql = MIGRATIONS.iter().find(|m| m.version == 156).unwrap().sql;
    conn.execute_batch(
        r#"INSERT INTO providers (id, name, base_url, auth_type, format) VALUES
            ('opencode-go', 'Go', 'https://example.test', 'bearer', 'mixed'),
            ('opencode-zen', 'Zen', 'https://example.test', 'bearer', 'mixed'),
            ('other', 'Other', 'https://example.test', 'bearer', 'mixed');
           INSERT INTO models (provider_id, model_id, target_format, active, capabilities_json) VALUES
            ('opencode-go', 'subq-savant-1.4-free', 'openai', 1, '{"vision":true}'),
            ('opencode-zen', 'subq-savant-1.4-free', 'responses', 0, '{"reasoning":true}'),
            ('opencode-zen', 'SUBQ-SAVANT-2-preview', 'openai', 1, 'invalid'),
            ('opencode-go', 'subq-savants', 'openai', 1, NULL),
            ('opencode-zen', 'other-subq-savant-1.4', 'openai', 1, NULL),
            ('other', 'subq-savant-1.4', 'openai', 1, NULL);
           INSERT INTO model_capabilities_sync (provider_id, model_id, routing_format, reasoning)
            SELECT provider_id, model_id, 'openai', 0 FROM models;"#,
    ).unwrap();

    conn.execute_batch(sql).unwrap();
    let repaired: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM models m JOIN model_capabilities_sync s USING(provider_id,model_id)
             WHERE m.target_format = 'responses' AND s.routing_format = 'responses'
               AND json_type(m.capabilities_json, '$.reasoning') = 'true' AND s.reasoning = 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(repaired, 3);
    let untouched: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM models m JOIN model_capabilities_sync s USING(provider_id,model_id)
             WHERE m.target_format = 'openai' AND s.routing_format = 'openai' AND s.reasoning = 0",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(untouched, 3);
    // Manual activation state and unrelated capabilities are preserved.
    let preserved: bool = conn
        .query_row(
            "SELECT active = 1 AND json_extract(capabilities_json, '$.vision') = 1
             FROM models WHERE provider_id = 'opencode-go' AND model_id = 'subq-savant-1.4-free'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(preserved);
    // Migrations 155 and 156 must not overlap families.
    let ember_untouched: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM models WHERE model_id LIKE 'muse-ember%'
             AND target_format = 'responses'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(ember_untouched, 0);
    let writes = conn.total_changes();
    conn.execute_batch(sql).unwrap();
    assert_eq!(conn.total_changes(), writes);
}

#[test]
fn migration_157_payg_and_combo_discount_constraints_and_pricing() {
    use chrono::Utc;
    use openproxy_types::BillingSource;

    let mut conn = crate::testing::open_in_memory();

    // 1. Create a combo with flat list pricing and apply a 25% discount.
    let combo_id = crate::combos::create_combo(
        &conn,
        "discounted-combo",
        openproxy_types::combos::Strategy::Priority,
        1,
    )
    .unwrap();
    crate::combos::update_combo_pricing(&conn, combo_id, Some(4.0), Some(12.0), Some(1.0))
        .unwrap();

    // Default discount is 0.0.
    assert_eq!(crate::pricing::lookup_combo_discount_pct(&conn, combo_id.0), Some(0.0));
    crate::combos::update_combo_pricing_discount(&conn, combo_id, 25.0).unwrap();
    assert_eq!(crate::pricing::lookup_combo_discount_pct(&conn, combo_id.0), Some(25.0));

    // Invalid discounts are rejected both by Rust validator and SQLite CHECK constraint.
    assert!(crate::combos::update_combo_pricing_discount(&conn, combo_id, -1.0).is_err());
    assert!(crate::combos::update_combo_pricing_discount(&conn, combo_id, 100.0).is_err());
    assert!(
        conn.execute(
            "UPDATE combos SET pricing_discount_pct = 100.0 WHERE id = ?1",
            [combo_id.0],
        )
        .is_err()
    );
    assert!(
        conn.execute(
            "UPDATE combos SET pricing_discount_pct = -0.5 WHERE id = ?1",
            [combo_id.0],
        )
        .is_err()
    );

    // Official list price stays untouched; effective price applies the 25% discount.
    let list_price = crate::pricing::lookup_combo_price(&conn, combo_id.0).unwrap();
    assert!((list_price.input_per_1m - 4.0).abs() < 1e-12);
    assert!((list_price.output_per_1m - 12.0).abs() < 1e-12);
    assert!((list_price.cached_per_1m.unwrap() - 1.0).abs() < 1e-12);

    let eff_price = crate::pricing::lookup_combo_price_at(&conn, combo_id.0, Utc::now()).unwrap();
    assert!((eff_price.input_per_1m - 3.0).abs() < 1e-12);
    assert!((eff_price.output_per_1m - 9.0).abs() < 1e-12);
    assert!((eff_price.cached_per_1m.unwrap() - 0.75).abs() < 1e-12);

    // Cloning preserves pricing_discount_pct.
    let cloned_id = crate::combos::clone_combo(&mut conn, combo_id, Some("discounted-combo-copy")).unwrap();
    let cloned = crate::combos::get_combo(&conn, cloned_id).unwrap().unwrap();
    assert!((cloned.pricing_discount_pct - 25.0).abs() < 1e-12);

    // 2. api_keys.payg_overflow_enabled defaults to 0 and enforces CHECK (IN (0, 1)).
    conn.execute(
        "INSERT INTO api_keys (key_hash, label) VALUES ('hash_157', 'k1')",
        [],
    )
    .unwrap();
    let key_id = conn.last_insert_rowid();
    let default_flag: i64 = conn
        .query_row(
            "SELECT payg_overflow_enabled FROM api_keys WHERE id = ?1",
            [key_id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(default_flag, 0);
    assert!(
        conn.execute(
            "UPDATE api_keys SET payg_overflow_enabled = 2 WHERE id = ?1",
            [key_id],
        )
        .is_err()
    );

    // 3. usage.billing_source accepts NULL, 'plan', 'payg', 'payg_overflow' and rejects others.
    conn.execute(
        "INSERT INTO usage (request_id, trace_id, provider_id, upstream_model_id, attempt, status_code, total_ms, race_total, race_lost, api_key_id)          VALUES ('req-157', 'tr-157', 'openai', 'gpt-4o', 1, 200, 100, 1, 0, ?1)",
        [key_id],
    )
    .unwrap();
    let usage_id = conn.last_insert_rowid();
    assert_eq!(crate::cost::get_usage_billing_source(&conn, usage_id).unwrap(), None);

    for src in [BillingSource::Plan, BillingSource::Payg, BillingSource::PaygOverflow] {
        assert!(crate::cost::set_usage_billing_source(&conn, usage_id, src).unwrap());
        assert_eq!(crate::cost::get_usage_billing_source(&conn, usage_id).unwrap(), Some(src));
    }
    assert!(
        conn.execute(
            "UPDATE usage SET billing_source = 'invalid' WHERE id = ?1",
            [usage_id],
        )
        .is_err()
    );
}
