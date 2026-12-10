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

#[test]
fn absent_access_fields_are_ignored() {
    let patch = parse_access_fields(&serde_json::json!({"label": "x"})).unwrap();
    assert_eq!(patch.allowed_models, UpdateField::Ignore);
    assert_eq!(patch.allowed_combos, UpdateField::Ignore);
    assert_eq!(patch.allowed_providers, UpdateField::Ignore);
    assert_eq!(patch.only_whitelisted, None);
    assert!(!patch.is_present());
}

#[test]
fn valid_access_fields_parse_into_set_and_bool() {
    let patch = parse_access_fields(&serde_json::json!({
        "allowed_models": ["gpt-4o", "claude-*"],
        "allowed_combos": [1, 42],
        "allowed_providers": ["openai"],
        "only_whitelisted": true,
    }))
    .unwrap();
    assert_eq!(
        patch.allowed_models,
        UpdateField::Set(vec!["gpt-4o".into(), "claude-*".into()])
    );
    assert_eq!(patch.allowed_combos, UpdateField::Set(vec![1, 42]));
    assert_eq!(
        patch.allowed_providers,
        UpdateField::Set(vec!["openai".into()])
    );
    assert_eq!(patch.only_whitelisted, Some(true));
    assert!(patch.is_present());
}

#[test]
fn null_access_arrays_parse_into_reset() {
    let patch = parse_access_fields(&serde_json::json!({
        "allowed_models": null,
        "allowed_combos": null,
        "allowed_providers": null,
    }))
    .unwrap();
    assert_eq!(patch.allowed_models, UpdateField::Reset);
    assert_eq!(patch.allowed_combos, UpdateField::Reset);
    assert_eq!(patch.allowed_providers, UpdateField::Reset);
    assert_eq!(patch.only_whitelisted, None);
    assert!(patch.is_present());
}

#[test]
fn invalid_access_field_types_are_rejected() {
    for bad in [
        serde_json::json!({"allowed_models": "gpt-4o"}),
        serde_json::json!({"allowed_models": 123}),
        serde_json::json!({"allowed_models": ["gpt-4o", 42]}),
        serde_json::json!({"allowed_models": [null]}),
        serde_json::json!({"allowed_providers": "openai"}),
        serde_json::json!({"allowed_providers": ["openai", true]}),
        serde_json::json!({"allowed_combos": 1}),
        serde_json::json!({"allowed_combos": "1"}),
        serde_json::json!({"allowed_combos": [1, "2"]}),
        serde_json::json!({"allowed_combos": [1.5]}),
        serde_json::json!({"allowed_combos": [true]}),
        serde_json::json!({"allowed_combos": [0]}),
        serde_json::json!({"allowed_combos": [-5]}),
        serde_json::json!({"only_whitelisted": null}),
        serde_json::json!({"only_whitelisted": "true"}),
        serde_json::json!({"only_whitelisted": 1}),
    ] {
        let err = parse_access_fields(&bad).expect_err("invalid access field must be rejected");
        assert!(
            matches!(err.0, CoreError::Validation(_)),
            "expected validation error for {bad}"
        );
    }

    let err = parse_access_fields(&serde_json::json!({"only_whitelisted": "yes"})).unwrap_err();
    assert_eq!(
        err.0.to_string(),
        CoreError::Validation("'only_whitelisted' must be a boolean".into()).to_string()
    );
}

#[test]
fn access_fields_with_tier_attach_are_rejected() {
    let err = validate_access_against_tier_request(true, UpdateField::Set(1))
        .expect_err("access + attach tier must fail");
    assert!(
        matches!(&err.0, CoreError::Validation(msg) if msg.contains("model/combo access cannot be set while linking a plan")),
        "unexpected error: {:?}",
        err.0
    );
}

#[test]
fn access_plan_ownership_rules_enforce_tier_link() {
    let temp_dir = openproxy_db::testing::TempDir::new("access-plan-rules").expect("mkdir");
    let mut conn = rusqlite::Connection::open(temp_dir.path().join("test.db")).expect("open");
    openproxy_db::migrations::run(&mut conn).expect("migrations");

    let (key, _plaintext) = core_api_keys::create(
        &conn,
        openproxy_core::api_keys::CreateApiKeyInput {
            label: Some("access-plan-test".into()),
            scopes: vec!["chat".into()],
            ..Default::default()
        },
        "test",
    )
    .expect("create key");

    // Planless key: setting access fields is allowed.
    ensure_access_update_allowed(&conn, key.id.0, true, UpdateField::Ignore)
        .expect("planless key must allow custom access");

    // Link key to a tier.
    conn.execute("INSERT INTO credit_tiers (name) VALUES ('pro')", [])
        .expect("insert tier");
    let tier_id = conn.last_insert_rowid();
    openproxy_core::credits::tiers::set_key_tier(&conn, key.id, Some(tier_id)).expect("link tier");

    // Tiered key without detach: setting access fields is rejected.
    let err = ensure_access_update_allowed(&conn, key.id.0, true, UpdateField::Ignore)
        .expect_err("tiered key without detach must reject custom access");
    assert!(
        matches!(&err.0, CoreError::Validation(msg) if msg.contains("this key has a plan: its model/combo access comes from the tier")),
        "unexpected error: {:?}",
        err.0
    );

    // Tiered key with attach request: also rejected.
    let err = ensure_access_update_allowed(&conn, key.id.0, true, UpdateField::Set(tier_id))
        .expect_err("access + attach tier must be rejected");
    assert!(
        matches!(&err.0, CoreError::Validation(msg) if msg.contains("model/combo access cannot be set while linking a plan")),
        "unexpected error: {:?}",
        err.0
    );

    // Tiered key with detach (tier_id: null): allowed.
    ensure_access_update_allowed(&conn, key.id.0, true, UpdateField::Reset)
        .expect("detach + custom access handover must be allowed");

    // Tiered key without access fields: allowed.
    ensure_access_update_allowed(&conn, key.id.0, false, UpdateField::Ignore)
        .expect("unrelated edits on tiered key must be allowed");

    // Missing key: returns NotFound.
    let err = ensure_access_update_allowed(&conn, 999_999, true, UpdateField::Ignore)
        .expect_err("missing key must return NotFound");
    assert!(
        matches!(err.0, CoreError::NotFound { .. }),
        "expected NotFound for missing key, got: {:?}",
        err.0
    );
}
