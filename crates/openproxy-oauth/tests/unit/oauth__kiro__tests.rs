use super::*;

#[test]
fn name_and_flow() {
    let p = KiroOAuthProvider::new();
    assert_eq!(p.name(), "kiro");
    assert_eq!(p.flow(), OAuthFlow::DeviceCode);
}

#[test]
fn kiro_provider_meta_serde_roundtrip() {
    let meta = KiroProviderMeta {
        client_id: "test-client-id".into(),
        client_secret: "test-client-secret".into(),
        profile_arn: Some("arn:aws:codewhisperer:us-east-1:123:profile/abc".into()),
        region: "us-east-1".into(),
        auth_method: None,
    };
    let json = serde_json::to_string(&meta).unwrap();
    let back: KiroProviderMeta = serde_json::from_str(&json).unwrap();
    assert_eq!(back.client_id, "test-client-id");
    assert_eq!(back.client_secret, "test-client-secret");
    assert_eq!(
        back.profile_arn.as_deref(),
        Some("arn:aws:codewhisperer:us-east-1:123:profile/abc")
    );
    assert_eq!(back.region, "us-east-1");
}

#[test]
fn kiro_provider_meta_default_region() {
    let raw = r#"{"client_id":"c","client_secret":"s"}"#;
    let meta: KiroProviderMeta = serde_json::from_str(raw).unwrap();
    assert_eq!(meta.region, "us-east-1");
    assert!(meta.profile_arn.is_none());
}

#[test]
fn test_read_profile_meta_null() {
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute(
        "CREATE TABLE accounts (id INTEGER PRIMARY KEY, oauth_provider_specific TEXT)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO accounts (id, oauth_provider_specific) VALUES (1, NULL)",
        [],
    )
    .unwrap();
    let meta = read_profile_meta(&conn, AccountId(1)).unwrap().unwrap();
    assert_eq!(meta.region, "us-east-1");
    assert!(meta.client_id.is_empty());
}

#[test]
fn sealed_meta_write_then_read_roundtrip() {
    let master_key = openproxy_db::secrets::MasterKey::generate().unwrap();
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute(
        "CREATE TABLE accounts (id INTEGER PRIMARY KEY, oauth_provider_specific TEXT)",
        [],
    )
    .unwrap();
    conn.execute("INSERT INTO accounts (id) VALUES (1)", [])
        .unwrap();

    let meta = KiroProviderMeta {
        client_id: "cid-123".into(),
        client_secret: "cs-456".into(),
        profile_arn: None,
        region: "us-east-1".into(),
        auth_method: None,
    };
    store_kiro_provider_specific(&conn, AccountId(1), &meta, Some(&master_key)).unwrap();

    // The stored blob must be sealed (not plaintext JSON).
    let stored: String = conn
        .query_row(
            "SELECT oauth_provider_specific FROM accounts WHERE id = 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        !stored.trim_start().starts_with('{'),
        "meta must be sealed, got plaintext"
    );

    let back = parse_kiro_provider_specific(Some(&stored), Some(&master_key)).unwrap();
    assert_eq!(back.client_id, "cid-123");
    assert_eq!(back.client_secret, "cs-456");
}

#[test]
fn sealed_blob_neither_decrypt_nor_parse_reads_default() {
    // Fail-closed: a tampered/planted non-JSON value must not be trusted and
    // must not fail the caller — it reads as default metadata.
    let garbage = "AQAmnRNn+tampered-blob";
    let meta = parse_kiro_provider_specific(Some(garbage), None).unwrap();
    assert!(meta.client_id.is_empty());
    assert_eq!(meta.region, "us-east-1");
}

#[test]
fn plaintext_legacy_row_still_reads_without_key() {
    // Runtime rows written before the seal (or by a no-key writer) parse as
    // legacy plaintext JSON until the boot adoption seals them.
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute(
        "CREATE TABLE accounts (id INTEGER PRIMARY KEY, oauth_provider_specific TEXT)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO accounts (id, oauth_provider_specific) VALUES (1, '{\"client_id\":\"legacy-cid\",\"client_secret\":\"cs\"}')",
        [],
    )
    .unwrap();
    let meta = read_profile_meta(&conn, AccountId(1)).unwrap().unwrap();
    assert_eq!(meta.client_id, "legacy-cid");
}

#[test]
fn region_validation_blocks_url_authority_and_path_injection() {
    assert!(is_valid_aws_region("us-east-1"));
    assert!(is_valid_aws_region("eu-central-1"));
    assert!(!is_valid_aws_region(""));
    assert!(!is_valid_aws_region("-us-east-1"));
    assert!(!is_valid_aws_region("us-east-1-"));
    assert!(!is_valid_aws_region("us-east-1.attacker.tld#"));
    assert!(!is_valid_aws_region("x@attacker.tld/"));
    assert!(!is_valid_aws_region("US-EAST-1"));
    assert!(!is_valid_aws_region("us-east-1:8443"));

    assert_eq!(
        kiro_oidc_base_url(Some("us-east-1.attacker.tld#")),
        "https://oidc.us-east-1.amazonaws.com"
    );
    assert_eq!(
        kiro_codewhisperer_host("x@attacker.tld/"),
        "https://codewhisperer.us-east-1.amazonaws.com"
    );
    assert_eq!(
        kiro_codewhisperer_host("eu-west-1"),
        "https://q.eu-west-1.amazonaws.com"
    );
}

static PENDING_CLIENTS_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn concurrent_device_codes_keep_isolated_oidc_clients() {
    let _guard = PENDING_CLIENTS_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let dev_a = "kiro-device-code-concurrent-A";
    let dev_b = "kiro-device-code-concurrent-B";

    store_client_for_device(dev_a, "cid-A".into(), "csec-A".into());
    store_client_for_device(dev_b, "cid-B".into(), "csec-B".into());

    assert_eq!(
        peek_client_for_device(dev_a),
        Some(("cid-A".to_string(), "csec-A".to_string()))
    );
    assert_eq!(
        peek_client_for_device(dev_b),
        Some(("cid-B".to_string(), "csec-B".to_string()))
    );

    // Taking device A must not erase device B.
    assert_eq!(
        take_client_for_device(dev_a),
        Some(("cid-A".to_string(), "csec-A".to_string()))
    );
    assert_eq!(peek_client_for_device(dev_a), None);
    assert_eq!(
        take_client_for_device(dev_b),
        Some(("cid-B".to_string(), "csec-B".to_string()))
    );
}

#[test]
fn read_profile_meta_sanitizes_malicious_stored_region_in_sqlite() {
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute(
        "CREATE TABLE accounts (id INTEGER PRIMARY KEY, oauth_provider_specific TEXT)",
        [],
    )
    .unwrap();
    conn.execute(
        r#"INSERT INTO accounts (id, oauth_provider_specific) VALUES (1, '{"client_id":"cid","client_secret":"cs","region":"us-east-1.attacker.tld#"}')"#,
        [],
    )
    .unwrap();

    let meta = read_profile_meta(&conn, AccountId(1)).unwrap().unwrap();
    assert_eq!(
        meta.region, DEFAULT_REGION,
        "malicious stored region must be sanitized to DEFAULT_REGION"
    );
    assert_eq!(
        kiro_oidc_base_url(Some(&meta.region)),
        "https://oidc.us-east-1.amazonaws.com"
    );
}

#[test]
fn pending_kiro_clients_respects_max_capacity_bound() {
    let _guard = PENDING_CLIENTS_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    PENDING_KIRO_CLIENTS.lock().clear();

    let total = MAX_PENDING_KIRO_CLIENTS + 16;
    for i in 0..total {
        store_client_for_device(
            &format!("cap-dev-{i}"),
            format!("cid-{i}"),
            format!("csec-{i}"),
        );
    }

    let current_len = PENDING_KIRO_CLIENTS.lock().len();
    assert!(
        current_len <= MAX_PENDING_KIRO_CLIENTS,
        "map size {current_len} exceeded MAX_PENDING_KIRO_CLIENTS ({MAX_PENDING_KIRO_CLIENTS})"
    );
    let newest = format!("cap-dev-{}", total - 1);
    assert_eq!(
        peek_client_for_device(&newest),
        Some((format!("cid-{}", total - 1), format!("csec-{}", total - 1)))
    );
    PENDING_KIRO_CLIENTS.lock().clear();
}

#[test]
fn read_and_store_profile_meta_uses_explicit_master_key_without_env() {
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute(
        "CREATE TABLE accounts (id INTEGER PRIMARY KEY, oauth_provider_specific TEXT)",
        [],
    )
    .unwrap();
    conn.execute("INSERT INTO accounts (id) VALUES (7)", [])
        .unwrap();

    // Generate an explicit key independent of OPENPROXY_MASTER_KEY in the env.
    let explicit_key = openproxy_db::secrets::MasterKey::generate().unwrap();
    let expected = KiroProviderMeta {
        client_id: "cid-from-file-key".to_string(),
        client_secret: "csec-from-file-key".to_string(),
        profile_arn: Some("arn:aws:codewhisperer:us-west-2:123456789012:profile/ABC".to_string()),
        region: "us-west-2".to_string(),
        auth_method: Some("oidc".to_string()),
    };

    profiles::store_kiro_provider_specific(&conn, AccountId(7), &expected, Some(&explicit_key))
        .expect("store sealed kiro meta with explicit key");

    let loaded = read_profile_meta_with_key(&conn, AccountId(7), Some(&explicit_key))
        .expect("read with explicit key")
        .expect("meta present");
    assert_eq!(loaded.client_id, "cid-from-file-key");
    assert_eq!(loaded.client_secret, "csec-from-file-key");
    assert_eq!(loaded.region, "us-west-2");
    assert_eq!(loaded.profile_arn, expected.profile_arn);
    assert_eq!(loaded.auth_method.as_deref(), Some("oidc"));

    // Without the explicit key (and with no matching env key), sealed blob fails closed.
    let wrong_key = openproxy_db::secrets::MasterKey::generate().unwrap();
    let fallback = read_profile_meta_with_key(&conn, AccountId(7), Some(&wrong_key))
        .expect("wrong key fails closed to default")
        .expect("default meta");
    assert!(fallback.client_id.is_empty());
    assert!(fallback.client_secret.is_empty());
}
