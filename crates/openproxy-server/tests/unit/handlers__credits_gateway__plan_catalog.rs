use super::*;

#[test]
fn only_valid_token_prices_can_be_used_for_estimates() {
    let mut p = Price {
        input_per_1m: 0.3,
        output_per_1m: 1.2,
        cached_per_1m: Some(0.0),
        ..Default::default()
    };
    assert!(valid_token_price(&p));
    p.cached_per_1m = None;
    assert!(valid_token_price(&p));
    p.kind = PriceKind::Audio;
    assert!(!valid_token_price(&p));
    p.kind = PriceKind::Chat;
    for invalid in [f64::NAN, f64::INFINITY, -0.01] {
        p.cached_per_1m = Some(invalid);
        assert!(!valid_token_price(&p));
        p.cached_per_1m = None;
        p.input_per_1m = invalid;
        assert!(!valid_token_price(&p));
        p.input_per_1m = 0.3;
        p.output_per_1m = invalid;
        assert!(!valid_token_price(&p));
        p.output_per_1m = 1.2;
    }
}

#[test]
fn providerless_models_require_identical_rates_across_every_target() {
    let pool = openproxy_db::conn::DbPool::test_pool_with_prefix("plan-pricing-models")
        .expect("test pool");
    let conn = pool.writer();
    for provider in ["plan-a", "plan-b"] {
        conn.execute("INSERT INTO providers (id, name, base_url, auth_type, format) VALUES (?1, ?1, 'https://example.com', 'bearer', 'openai')", [provider]).unwrap();
        openproxy_db::models::create_custom(
            &conn,
            &openproxy_types::ProviderId::new(provider),
            &openproxy_types::ModelId::new("plan-model"),
            None,
            openproxy_types::TargetFormat::Openai,
            0,
            None,
        )
        .unwrap();
        conn.execute("INSERT INTO model_capabilities_sync (provider_id, model_id, pricing_input_per_1m, pricing_output_per_1m, pricing_cached_per_1m) VALUES (?1, 'plan-model', 0.3, 1.2, 0.0)", [provider]).unwrap();
    }
    let catalog = PlanCatalog::load(&conn).unwrap();
    let price = catalog.model_price(&conn, "plan-model").unwrap();
    assert_eq!(price.input_per_1m, 0.3);
    assert_eq!(price.cached_per_1m, Some(0.0));
    conn.execute(
        "UPDATE model_capabilities_sync SET pricing_input_per_1m=0.6 WHERE provider_id='plan-b'",
        [],
    )
    .unwrap();
    assert!(
        catalog.model_price(&conn, "plan-model").is_none(),
        "different targets cannot be advertised as the cheapest rate"
    );
    assert_eq!(
        catalog
            .model_price(&conn, "plan-a/plan-model")
            .unwrap()
            .input_per_1m,
        0.3
    );
    assert_eq!(
        catalog
            .model_price(&conn, "plan-b/plan-model")
            .unwrap()
            .input_per_1m,
        0.6
    );
    assert!(catalog.model_price(&conn, "plan-*").is_none());
}

#[test]
fn catalog_preserves_badge_identity_and_never_invents_missing_rates() {
    let conn = Connection::open_in_memory().unwrap();
    // Empty snapshots need no schema or network to prove the unknown path.
    let catalog = PlanCatalog {
        combos: vec![],
        models: vec![],
    };
    let entries = catalog
        .prices(
            &conn,
            &["unknown".into(), "provider/*".into()],
            &["combo:missing".into()],
        )
        .unwrap();
    let value = serde_json::to_value(entries).unwrap();
    assert_eq!(value[0]["name"], "unknown");
    assert_eq!(value[0]["combo"], false);
    assert_eq!(value[2]["name"], "missing");
    assert_eq!(value[2]["combo"], true);
    for entry in value.as_array().unwrap() {
        assert!(entry["pricing_input_per_1m"].is_null());
        assert!(entry["pricing_output_per_1m"].is_null());
        assert!(entry["pricing_schedule"].is_null());
    }
}
