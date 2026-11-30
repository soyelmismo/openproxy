use super::*;

fn seeded_pool() -> Arc<DbPool> {
    let pool = DbPool::test_pool_with_prefix("openproxy-autoclaw-checkin-test").expect("open pool");
    {
        let conn = pool.open_connection().expect("open conn");
        conn.execute(
            "INSERT INTO providers(id, name, base_url, auth_type, format) \
             VALUES ('zai', 'Z.ai', 'https://x', 'oauth', 'openai')",
            [],
        )
        .expect("seed provider");
        conn.execute(
            "INSERT INTO accounts(provider_id, label, auth_type, active, health_status) \
             VALUES ('zai', 'active', 'oauth', 1, 'healthy')",
            [],
        )
        .expect("seed active");
        conn.execute(
            "INSERT INTO accounts(provider_id, label, auth_type, active, health_status) \
             VALUES ('zai', 'paused', 'oauth', 0, 'healthy')",
            [],
        )
        .expect("seed paused");
        conn.execute(
            "INSERT INTO accounts(provider_id, label, auth_type, active, health_status) \
             VALUES ('zai', 'unhealthy', 'oauth', 0, 'unhealthy')",
            [],
        )
        .expect("seed unhealthy");
        conn.execute(
            "INSERT INTO accounts(provider_id, label, auth_type, active, health_status) \
             VALUES ('zai', 'key-only', 'api_key', 1, 'healthy')",
            [],
        )
        .expect("seed key-only");
    }
    Arc::new(pool)
}

#[test]
fn candidates_include_paused_and_unhealthy_oauth_accounts() {
    let pool = seeded_pool();
    let master_key = MasterKey::generate().expect("generate key");
    let conn = pool.reader();
    let ids = gather_candidate_accounts(&conn, &master_key);
    assert_eq!(
        ids.len(),
        3,
        "active + paused + unhealthy oauth accounts; api-key-only excluded"
    );
}

#[test]
fn candidates_exclude_accounts_already_claimed_today() {
    let pool = seeded_pool();
    let master_key = MasterKey::generate().expect("generate key");
    let claimed_blob = openproxy_db::accounts::encrypt_oauth_provider_specific(
        &serde_json::json!({ "last_checkin_date": today_utc() }).to_string(),
        &master_key,
    )
    .expect("encrypt blob");
    {
        let conn = pool.open_connection().expect("open conn");
        conn.execute(
            "UPDATE accounts SET oauth_provider_specific = ?1 WHERE label = 'paused'",
            rusqlite::params![claimed_blob],
        )
        .expect("mark claimed");
    }
    let conn = pool.reader();
    let ids = gather_candidate_accounts(&conn, &master_key);
    assert_eq!(ids.len(), 2, "the claimed-today account is gated out");
}

#[test]
fn gate_matches_only_the_exact_today_date() {
    assert!(already_claimed_today(
        Some(r#"{"last_checkin_date":"2026-11-11"}"#),
        "2026-11-11"
    ));
    assert!(!already_claimed_today(
        Some(r#"{"last_checkin_date":"2026-11-10"}"#),
        "2026-11-11"
    ));
    assert!(!already_claimed_today(Some("not json"), "2026-11-11"));
    assert!(!already_claimed_today(None, "2026-11-11"));
    assert!(!already_claimed_today(
        Some(r#"{"last_checkin_date":7}"#),
        "2026-11-11"
    ));
}
