use super::*;
use openproxy_core::api_key_quotas::QuotaCaps;

#[test]
fn absent_quota_is_a_noop() {
    assert_eq!(
        parse_quota_field(&serde_json::json!({})).unwrap(),
        QuotaPatch::Unchanged
    );
    assert_eq!(
        parse_quota_field(&serde_json::json!({"label": "x"})).unwrap(),
        QuotaPatch::Unchanged
    );
}

#[test]
fn null_quota_requests_a_clear() {
    assert_eq!(
        parse_quota_field(&serde_json::json!({"quota": null})).unwrap(),
        QuotaPatch::Clear
    );
}

#[test]
fn caps_parse_with_null_windows() {
    let out = parse_quota_field(&serde_json::json!({
        "quota": {"weekly_usd_cap": 7.5, "five_hour_usd_cap": null}
    }))
    .unwrap();
    assert_eq!(
        out,
        QuotaPatch::Set(QuotaCaps {
            weekly_usd_cap: Some(7.5),
            five_hour_usd_cap: None,
        })
    );
}

#[test]
fn zero_negative_and_non_numeric_caps_are_rejected() {
    for bad in [
        serde_json::json!(0.0),
        serde_json::json!(-1.0),
        serde_json::json!("5"),
        serde_json::json!(true),
    ] {
        let body = serde_json::json!({ "quota": { "weekly_usd_cap": bad } });
        assert!(
            parse_quota_field(&body).is_err(),
            "bad cap must be rejected"
        );
    }
}

#[test]
fn unknown_quota_keys_are_rejected() {
    let body = serde_json::json!({ "quota": { "monthly_usd_cap": 10.0 } });
    assert!(parse_quota_field(&body).is_err());
}

#[test]
fn non_object_quota_is_rejected() {
    assert!(parse_quota_field(&serde_json::json!({"quota": 5})).is_err());
    assert!(parse_quota_field(&serde_json::json!({"quota": []})).is_err());
}

#[test]
fn quota_fetch_for_a_planless_key_returns_null_tier() {
    let temp_dir = openproxy_db::testing::TempDir::new("quota-fetch-test").expect("mkdir");
    let mut conn = rusqlite::Connection::open(temp_dir.path().join("test.db")).expect("open");
    openproxy_db::migrations::run(&mut conn).expect("migrations");
    let (key, _plaintext) = core_api_keys::create(
        &conn,
        openproxy_core::api_keys::CreateApiKeyInput {
            label: Some("quota-fetch".into()),
            scopes: vec!["chat".into()],
            ..Default::default()
        },
        "test",
    )
    .expect("create key");
    let caps = QuotaCaps {
        weekly_usd_cap: Some(7.5),
        five_hour_usd_cap: None,
    };
    openproxy_core::api_key_quotas::upsert(&conn, key.id, &caps).expect("upsert");

    let out = fetch_key_quota(&conn, key.id.0).expect("fetch must not fail on NULL tier_id");
    assert_eq!(out["tier_id"], serde_json::Value::Null);
    assert_eq!(out["enabled"], serde_json::json!(true));
    assert_eq!(out["caps"]["weekly_usd_cap"], serde_json::json!(7.5));
    assert_eq!(out["caps"]["five_hour_usd_cap"], serde_json::Value::Null);
}
