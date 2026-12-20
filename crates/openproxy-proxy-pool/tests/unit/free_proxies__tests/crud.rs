use super::setup_test_db;
use crate::free_proxies::*;

#[test]
fn test_crud_custom_proxy() {
    let conn = setup_test_db();

    let p = add_custom_proxy(&conn, "1.2.3.4", 8080, "http", Some("US"), None, None).unwrap();
    assert_eq!(p.host, "1.2.3.4");
    assert_eq!(p.port, 8080);
    assert_eq!(p.r#type, "http");
    assert_eq!(p.country_code.as_deref(), Some("US"));
    assert_eq!(p.status, "unknown");

    let list = list_proxies(&conn, None, None, None, None, None, None).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, p.id);

    update_proxy_status(&conn, &p.id, "alive", Some(150)).unwrap();

    let list2 = list_proxies(&conn, None, Some("alive"), None, None, None, None).unwrap();
    assert_eq!(list2.len(), 1);
    assert_eq!(list2[0].status, "alive");
    assert_eq!(list2[0].latency_ms, Some(150));

    delete_proxy(&conn, &p.id).unwrap();
    let list3 = list_proxies(&conn, None, None, None, None, None, None).unwrap();
    assert_eq!(list3.len(), 0);
}

#[test]
fn test_upsert_scraped_proxies() {
    let mut conn = setup_test_db();

    let scraped = vec![
        super::scraped_with_country("proxifly", "1.1.1.1", 3128, "https", "FR"),
        super::scraped("iplocate", "8.8.8.8", 1080, "socks5"),
        super::scraped("private_ssrf", "10.0.0.1", 3128, "http"),
        super::scraped("metadata_ssrf", "169.254.169.254", 80, "http"),
    ];

    upsert_scraped_proxies(&mut conn, &scraped).unwrap();

    let list = list_proxies(&conn, None, None, None, None, None, None).unwrap();
    assert_eq!(list.len(), 2);

    upsert_scraped_proxies(&mut conn, &scraped).unwrap();
    let list2 = list_proxies(&conn, None, None, None, None, None, None).unwrap();
    assert_eq!(list2.len(), 2);
}

#[test]
fn test_get_or_assign_provider_proxy_flow() {
    let conn = setup_test_db();

    let provider_id = crate::ids::ProviderId::new("test-provider");

    conn.execute(
        "INSERT INTO providers (id, name, base_url, auth_type, format) VALUES (?1, 'Test', 'http://localhost', 'bearer', 'openai')",
        rusqlite::params![provider_id.0],
    ).unwrap();

    let proxy = get_or_assign_provider_proxy(&conn, &provider_id, None).unwrap();
    assert_eq!(proxy, None);

    conn.execute(
        "UPDATE providers SET use_proxies = 1 WHERE id = ?1",
        rusqlite::params![provider_id.0],
    )
    .unwrap();

    assert!(get_or_assign_provider_proxy(&conn, &provider_id, None).is_err());

    let p = add_custom_proxy(&conn, "1.2.3.4", 8080, "socks5", None, None, None).unwrap();
    update_proxy_status(&conn, &p.id, "alive", Some(100)).unwrap();

    let proxy = get_or_assign_provider_proxy(&conn, &provider_id, None).unwrap();
    assert_eq!(proxy, Some("socks5://1.2.3.4:8080".to_string()));

    openproxy_db::cooldowns::add_provider_proxy_cooldown(
        &conn,
        "test-provider",
        &p.id,
        std::time::Duration::from_mins(15),
    )
    .unwrap();

    assert!(get_or_assign_provider_proxy(&conn, &provider_id, None).is_err());

    let p2 = add_custom_proxy(&conn, "5.6.7.8", 9090, "http", None, None, None).unwrap();
    update_proxy_status(&conn, &p2.id, "alive", Some(120)).unwrap();

    let proxy_after_cooldown = get_or_assign_provider_proxy(&conn, &provider_id, None).unwrap();
    assert_eq!(
        proxy_after_cooldown,
        Some("http://5.6.7.8:9090".to_string())
    );

    let bound_id: Option<String> = conn
        .query_row(
            "SELECT current_proxy_id FROM providers WHERE id = ?1",
            rusqlite::params![provider_id.0],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(bound_id.as_deref(), Some(p2.id.as_str()));

    let proxy2 = get_or_assign_provider_proxy(&conn, &provider_id, None).unwrap();
    assert_eq!(proxy2, Some("http://5.6.7.8:9090".to_string()));

    update_proxy_status(&conn, &p2.id, "dead", Some(9999)).unwrap();
    assert!(get_or_assign_provider_proxy(&conn, &provider_id, None).is_err());
}

#[test]
fn test_get_candidate_proxies_for_provider() {
    let conn = openproxy_db::testing::open_in_memory();

    let provider_id = openproxy_types::ids::ProviderId::new("zen-provider");
    crate::providers::create(
        &conn,
        crate::providers::NewProvider {
            id: &provider_id,
            name: "Zen Provider",
            base_url: "https://api.example.com",
            auth_type: openproxy_types::providers::AuthType::None,
            format: openproxy_types::providers::ProviderFormat::Openai,
            extra_headers_json: None,
            auto_activate_keyword: None,
            rate_limit_scope: openproxy_types::providers::RateLimitScope::Account,
        },
    )
    .unwrap();
    conn.execute(
        "UPDATE providers SET use_proxies = 1 WHERE id = 'zen-provider'",
        [],
    )
    .unwrap();

    conn.execute(
        "INSERT INTO free_proxies (id, source, host, port, type, status, latency_ms) VALUES ('p1', 'test', '1.1.1.1', 8080, 'socks5', 'alive', 10)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO free_proxies (id, source, host, port, type, username, password, status, latency_ms) VALUES ('p2', 'test', '2.2.2.2', 8080, 'http', 'u', 'p', 'alive', 20)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO free_proxies (id, source, host, port, type, status, latency_ms) VALUES ('p3', 'test', '3.3.3.3', 8080, 'http', 'alive', 30)",
        [],
    )
    .unwrap();

    let candidates = get_candidate_proxies_for_provider(&conn, &provider_id, 2).unwrap();
    assert_eq!(candidates.len(), 2);

    openproxy_db::cooldowns::add_provider_proxy_cooldown(
        &conn,
        provider_id.as_str(),
        "p1",
        std::time::Duration::from_secs(3600),
    )
    .unwrap();

    let candidates_after_cd = get_candidate_proxies_for_provider(&conn, &provider_id, 3).unwrap();
    assert_eq!(candidates_after_cd.len(), 2);
    assert!(!candidates_after_cd.iter().any(|(id, _)| id == "p1"));
}

#[test]
fn test_get_proxy_status_by_url() {
    let conn = setup_test_db();

    let p = add_custom_proxy(&conn, "1.2.3.4", 8080, "socks5", None, None, None).unwrap();

    assert_eq!(
        get_proxy_status_by_url(&conn, "socks5://1.2.3.4:8080"),
        Some("unknown".to_string())
    );

    update_proxy_status(&conn, &p.id, "alive", Some(100)).unwrap();
    assert_eq!(
        get_proxy_status_by_url(&conn, "socks5://1.2.3.4:8080"),
        Some("alive".to_string())
    );

    assert_eq!(get_proxy_status_by_url(&conn, "1.2.3.4:8080"), None);
    assert_eq!(get_proxy_status_by_url(&conn, "socks5://1.2.3.4"), None);
    assert_eq!(
        get_proxy_status_by_url(&conn, "socks5://9.9.9.9:8080"),
        None
    );
}

#[test]
fn test_proxy_sources_crud() {
    let conn = setup_test_db();

    let src = create_proxy_source(
        &conn,
        &CreateProxySourceInput {
            name: "Test Source".to_string(),
            url: "http://example.com/proxies.txt".to_string(),
            priority: Some(5),
            active: Some(true),
            default_protocol: Some("socks5".to_string()),
        },
    )
    .unwrap();

    assert_eq!(src.name, "Test Source");
    assert_eq!(src.url, "http://example.com/proxies.txt");
    assert_eq!(src.priority, 5);
    assert_eq!(src.default_protocol.as_deref(), Some("socks5"));

    let list = list_proxy_sources(&conn).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, src.id);

    let fetched = get_proxy_source(&conn, &src.id).unwrap().unwrap();
    assert_eq!(fetched.name, "Test Source");

    let updated = update_proxy_source(
        &conn,
        &src.id,
        UpdateProxySourceInput {
            name: Some("Updated Source".to_string()),
            url: None,
            priority: Some(10),
            active: None,
            default_protocol: PatchField::Missing,
        },
    )
    .unwrap();

    assert_eq!(updated.name, "Updated Source");
    assert_eq!(updated.priority, 10);
    assert!(updated.active);
    assert_eq!(updated.default_protocol.as_deref(), Some("socks5"));

    // Insert a proxy belonging to this source
    conn.execute(
        "INSERT INTO free_proxies (id, source, host, port, type, status) VALUES ('p-source-test', 'Updated Source', '1.2.3.4', 8080, 'http', 'alive')",
        [],
    ).unwrap();
    let count_before: i64 = conn
        .query_row(
            "SELECT count(*) FROM free_proxies WHERE source = 'Updated Source'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(count_before, 1);

    // Verify active can be toggled off and purges proxies
    let toggled_off = update_proxy_source(
        &conn,
        &src.id,
        UpdateProxySourceInput {
            name: None,
            url: None,
            priority: None,
            active: Some(false),
            default_protocol: PatchField::Missing,
        },
    )
    .unwrap();
    assert!(!toggled_off.active);

    let count_after: i64 = conn
        .query_row(
            "SELECT count(*) FROM free_proxies WHERE source = 'Updated Source'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        count_after, 0,
        "Proxies belonging to deactivated source must be purged"
    );

    let fetched_off = get_proxy_source(&conn, &src.id).unwrap().unwrap();
    assert!(!fetched_off.active);

    // Verify active can be toggled back on
    let toggled_on = update_proxy_source(
        &conn,
        &src.id,
        UpdateProxySourceInput {
            name: None,
            url: None,
            priority: None,
            active: Some(true),
            default_protocol: PatchField::Missing,
        },
    )
    .unwrap();
    assert!(toggled_on.active);

    let list_after = list_proxy_sources(&conn).unwrap();
    assert_eq!(list_after.len(), 1);
    assert!(list_after[0].active);
}

#[test]
fn test_direct_first_get_or_assign_provider_proxy() {
    let conn = setup_test_db();

    let provider_id = crate::ids::ProviderId::new("df-provider");

    conn.execute(
        "INSERT INTO providers (id, name, base_url, auth_type, format, use_proxies, direct_first) \
         VALUES (?1, 'DF Provider', 'http://localhost', 'bearer', 'openai', 1, 1)",
        rusqlite::params![provider_id.0],
    )
    .unwrap();

    let p = add_custom_proxy(&conn, "1.1.1.1", 8080, "socks5", None, None, None).unwrap();
    update_proxy_status(&conn, &p.id, "alive", Some(100)).unwrap();

    // With direct_first = 1 and current_proxy_id = None, must return None (direct host connection)
    let proxy = get_or_assign_provider_proxy(&conn, &provider_id, None).unwrap();
    assert_eq!(
        proxy, None,
        "must return None when direct_first is enabled and no proxy assigned yet"
    );

    // Assign proxy from pool on rotation
    let assigned =
        openproxy_db::free_proxies::assign_new_proxy(&conn, &provider_id, None, false).unwrap();
    assert_eq!(assigned, Some("socks5://1.1.1.1:8080".to_string()));

    // Now get_or_assign_provider_proxy returns the assigned proxy
    let proxy_after = get_or_assign_provider_proxy(&conn, &provider_id, None).unwrap();
    assert_eq!(proxy_after, Some("socks5://1.1.1.1:8080".to_string()));

    // Resetting current_proxy_id back to None restores direct IP connection
    openproxy_db::providers::update_current_proxy(&conn, &provider_id, None).unwrap();
    let proxy_reset = get_or_assign_provider_proxy(&conn, &provider_id, None).unwrap();
    assert_eq!(
        proxy_reset, None,
        "must return None again after resetting current_proxy_id"
    );
}

#[test]
fn test_proxy_source_default_protocol_update_semantics() {
    let conn = setup_test_db();
    let src = create_proxy_source(
        &conn,
        &CreateProxySourceInput {
            name: "Protocol Source".to_string(),
            url: "http://example.com/socks5.txt".to_string(),
            priority: None,
            active: None,
            default_protocol: Some("SOCKS5H".to_string()),
        },
    )
    .unwrap();
    assert_eq!(src.default_protocol.as_deref(), Some("socks5"));

    let preserved = update_proxy_source(
        &conn,
        &src.id,
        UpdateProxySourceInput {
            name: None,
            url: None,
            priority: None,
            active: None,
            default_protocol: PatchField::Missing,
        },
    )
    .unwrap();
    assert_eq!(preserved.default_protocol.as_deref(), Some("socks5"));

    let cleared = update_proxy_source(
        &conn,
        &src.id,
        UpdateProxySourceInput {
            name: None,
            url: None,
            priority: None,
            active: None,
            default_protocol: PatchField::Clear,
        },
    )
    .unwrap();
    assert_eq!(cleared.default_protocol, None);

    let invalid = update_proxy_source(
        &conn,
        &src.id,
        UpdateProxySourceInput {
            name: None,
            url: None,
            priority: None,
            active: None,
            default_protocol: PatchField::Set("ftp".to_string()),
        },
    );
    assert!(invalid.is_err());
}

#[test]
fn test_builtin_proxy_source_rejects_default_protocol() {
    let conn = setup_test_db();
    let src = create_proxy_source(
        &conn,
        &CreateProxySourceInput {
            name: "Built-in test".into(),
            url: "https://example.com/list.json".into(),
            priority: None,
            active: None,
            default_protocol: None,
        },
    )
    .unwrap();
    conn.execute(
        "UPDATE proxy_sources SET is_builtin = 1 WHERE id = ?1",
        [&src.id],
    )
    .unwrap();

    let result = update_proxy_source(
        &conn,
        &src.id,
        UpdateProxySourceInput {
            name: None,
            url: None,
            priority: None,
            active: None,
            default_protocol: PatchField::Set("socks5".into()),
        },
    );
    assert!(
        result.is_err(),
        "built-in sources must reject a custom default protocol"
    );
}

#[test]
fn test_update_proxy_source_input_patch_field_json_roundtrip() {
    let missing_in = UpdateProxySourceInput {
        name: Some("Src".into()),
        url: None,
        priority: None,
        active: None,
        default_protocol: PatchField::Missing,
    };
    let missing_json = serde_json::to_string(&missing_in).expect("serialize missing");
    assert!(
        !missing_json.contains("default_protocol"),
        "Missing must omit key from JSON: {missing_json}"
    );
    let missing_out: UpdateProxySourceInput =
        serde_json::from_str(&missing_json).expect("deserialize missing");
    assert_eq!(missing_out.default_protocol, PatchField::Missing);

    let clear_in = UpdateProxySourceInput {
        name: None,
        url: None,
        priority: None,
        active: None,
        default_protocol: PatchField::Clear,
    };
    let clear_json = serde_json::to_string(&clear_in).expect("serialize clear");
    assert!(
        clear_json.contains("\"default_protocol\":null"),
        "Clear must serialize as null: {clear_json}"
    );
    let clear_out: UpdateProxySourceInput =
        serde_json::from_str(&clear_json).expect("deserialize clear");
    assert_eq!(clear_out.default_protocol, PatchField::Clear);

    let set_in = UpdateProxySourceInput {
        name: None,
        url: None,
        priority: None,
        active: None,
        default_protocol: PatchField::Set("socks5".to_string()),
    };
    let set_json = serde_json::to_string(&set_in).expect("serialize set");
    assert!(
        set_json.contains("\"default_protocol\":\"socks5\""),
        "Set must serialize string value: {set_json}"
    );
    let set_out: UpdateProxySourceInput = serde_json::from_str(&set_json).expect("deserialize set");
    assert_eq!(
        set_out.default_protocol,
        PatchField::Set("socks5".to_string())
    );
}

#[test]
fn free_proxy_serialization_omits_password() {
    let proxy = crate::free_proxies::FreeProxy {
        id: "p-secret".to_string(),
        source: "custom".to_string(),
        host: "203.0.113.10".to_string(),
        port: 8080,
        r#type: "http".to_string(),
        country_code: Some("US".to_string()),
        status: "alive".to_string(),
        latency_ms: Some(42),
        last_validated: None,
        username: Some("proxyuser".to_string()),
        password: Some("super-secret-pass".to_string()),
        priority: 0,
        created_at: "2026-01-01T00:00:00Z".to_string(),
        updated_at: "2026-01-01T00:00:00Z".to_string(),
    };
    let json = serde_json::to_string(&proxy).expect("serialize FreeProxy");
    assert!(
        !json.contains("super-secret-pass"),
        "password value must not be serialized: {json}"
    );
    assert!(
        !json.contains("\"password\""),
        "password key must not be serialized: {json}"
    );
    assert!(json.contains("proxyuser"), "username may remain visible");
}
