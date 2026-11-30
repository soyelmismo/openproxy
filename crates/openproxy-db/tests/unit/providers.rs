use super::*;

fn test_conn() -> Connection {
    let mut conn = Connection::open_in_memory().expect("open memory db");
    crate::migrations::run(&mut conn).expect("run migrations");
    conn
}

#[test]
fn test_provider_favicon_crud_and_has_favicon() {
    let conn = test_conn();
    let pid = ProviderId::new("test-fav-prov");
    create(
        &conn,
        NewProvider {
            id: &pid,
            name: "Favicon Test Provider",
            base_url: "https://fav.example.com",
            auth_type: AuthType::Bearer,
            format: ProviderFormat::Openai,
            extra_headers_json: None,
            auto_activate_keyword: None,
            rate_limit_scope: RateLimitScope::Account,
        },
    )
    .expect("create provider");

    // Before favicon: has_favicon is false, get returns None
    let p = get(&conn, &pid).expect("get").expect("found");
    assert!(!p.has_favicon, "initially false");
    assert_eq!(
        get_provider_favicon(&conn, pid.as_str()).expect("get_fav"),
        None
    );

    // Store favicon
    let fake_icon = b"\x89PNG\r\n\x1a\nfakeimagebytes";
    set_provider_favicon(&conn, pid.as_str(), "image/png", fake_icon).expect("set_fav");

    // After favicon: has_favicon is true, get returns data
    let p2 = get(&conn, &pid).expect("get").expect("found");
    assert!(p2.has_favicon, "has_favicon must be true");
    let (mime, data) = get_provider_favicon(&conn, pid.as_str())
        .expect("get_fav")
        .expect("found favicon");
    assert_eq!(mime, "image/png");
    assert_eq!(data, fake_icon);

    // Update favicon
    let fake_ico = b"\x00\x00\x01\x00newbytes";
    set_provider_favicon(&conn, pid.as_str(), "image/x-icon", fake_ico).expect("update_fav");
    let (mime2, data2) = get_provider_favicon(&conn, pid.as_str())
        .expect("get_fav")
        .expect("found favicon");
    assert_eq!(mime2, "image/x-icon");
    assert_eq!(data2, fake_ico);

    // Delete favicon
    delete_provider_favicon(&conn, pid.as_str()).expect("del_fav");
    let p3 = get(&conn, &pid).expect("get").expect("found");
    assert!(!p3.has_favicon, "has_favicon must be false after deletion");
    assert_eq!(
        get_provider_favicon(&conn, pid.as_str()).expect("get_fav"),
        None
    );
}

#[test]
fn test_delete_provider_cascades_combo_targets() {
    let conn = test_conn();
    let pid = ProviderId::new("custom-test-prov");
    create(
        &conn,
        NewProvider {
            id: &pid,
            name: "Custom Test Prov",
            base_url: "https://custom.example.com",
            auth_type: AuthType::Bearer,
            format: ProviderFormat::Openai,
            extra_headers_json: None,
            auto_activate_keyword: None,
            rate_limit_scope: RateLimitScope::Account,
        },
    )
    .expect("create provider");

    // Insert a combo and a combo_target referencing this provider
    conn.execute(
        "INSERT INTO combos (name, strategy) VALUES ('test-combo', 'round_robin')",
        [],
    )
    .expect("insert combo");
    let combo_id = conn.last_insert_rowid();

    conn.execute(
        "INSERT INTO combo_targets (combo_id, provider_id, priority_order) VALUES (?1, ?2, 1)",
        rusqlite::params![combo_id, pid.as_str()],
    )
    .expect("insert combo_target");

    // Deleting the provider must succeed cleanly without FK error
    delete(&conn, &pid).expect("delete provider succeeds");

    // Verify provider is gone
    assert!(get(&conn, &pid).expect("get provider").is_none());

    // Verify combo_targets referencing that provider was also removed
    let target_count: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM combo_targets WHERE provider_id = ?1",
            rusqlite::params![pid.as_str()],
            |r| r.get(0),
        )
        .expect("count targets");
    assert_eq!(
        target_count, 0,
        "combo target must be removed with provider"
    );
}
