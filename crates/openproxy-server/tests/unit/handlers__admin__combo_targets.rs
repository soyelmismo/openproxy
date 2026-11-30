use super::*;

fn make_test_target(id: i64, combo_id: i64) -> types_combos::ComboTargetWithModel {
    types_combos::ComboTargetWithModel {
        id: ComboTargetId(id),
        combo_id: ComboId(combo_id),
        model_row_id: None,
        account_id: None,
        priority_order: 1,
        weight: 1,
        active: true,
        reserve: false,
        cooldown_mode: None,
        cooldown_base_secs: None,
        cooldown_max_secs: None,
        cooldown_factor: None,
        in_cooldown: false,
        cooldown_reason: None,
        cooldown_until: None,
        provider_id: openproxy_types::ProviderId("openai".to_string()),
        model_id: "test".into(),
        model_display_name: Some("Test".into()),
        context_length: Some(4096),
        max_output_tokens: Some(4096),
        provider_active: true,
        is_missing: false,
        sub_combo_id: None,
        sub_combo_name: None,
        thinking_effort: None,
        description: None,
        selected_accounts: None,
        client_profile: None,
        model_client_profile: None,
        system_prefixes_count: 0,
    }
}

#[test]
fn test_build_skipped_target_entry() {
    // Test sub_combo skip
    let mut t_sub = make_test_target(1, 2);
    t_sub.sub_combo_id = Some(ComboId(3));
    t_sub.sub_combo_name = Some("Sub".into());
    let res_sub = build_skipped_target_entry(&t_sub).expect("Should be skipped");
    assert_eq!(res_sub["target_id"], 1);
    assert_eq!(res_sub["sub_combo_id"], 3);
    assert_eq!(res_sub["skipped"], true);

    // Test cooldown skip
    let mut t_cd = make_test_target(2, 2);
    t_cd.model_row_id = Some(ModelRowId(4));
    t_cd.account_id = Some(openproxy_types::AccountId(5));
    t_cd.in_cooldown = true;
    t_cd.cooldown_reason = Some("Rate limited".into());
    t_cd.provider_id = openproxy_types::ProviderId("anthropic".to_string());
    let res_cd = build_skipped_target_entry(&t_cd).expect("Should be skipped");
    assert_eq!(res_cd["target_id"], 2);
    assert_eq!(res_cd["error_msg"], "in_cooldown: Rate limited");
    assert_eq!(res_cd["skipped"], true);

    // Test active not skipped
    let mut t_active = t_cd;
    t_active.in_cooldown = false;
    assert!(build_skipped_target_entry(&t_active).is_none());
}

async fn create_test_app_state() -> (AppState, openproxy_db::testing::TempDir) {
    let temp_dir = openproxy_db::testing::TempDir::new("openproxy-combo-test").expect("mkdir");
    let pool = std::sync::Arc::new(
        openproxy_db::DbPool::open(&temp_dir.path().join("test.db")).expect("open pool"),
    );
    {
        let mut w = pool.writer();
        openproxy_db::migrations::run(&mut w).expect("migrations");
    }
    let mk = openproxy_db::secrets::MasterKey::generate().unwrap();
    let adapters = std::sync::Arc::new(parking_lot::RwLock::new(std::sync::Arc::new(
        openproxy_adapters::adapters::builtin_adapters(),
    )));
    let state = AppState::for_test(
        openproxy_core::AppConfig::default(),
        pool,
        std::sync::Arc::new(mk),
        adapters,
    );
    (state, temp_dir)
}

#[tokio::test]
async fn test_run_fan_out_combo_tests_skipped_and_concurrent() {
    let (state, _temp_dir) = create_test_app_state().await;
    let (tx, _rx) = tokio::sync::watch::channel(None);
    let mut t1 = make_test_target(101, 10);
    t1.sub_combo_id = Some(ComboId(20));
    let mut t2 = make_test_target(102, 10);
    t2.in_cooldown = true;
    t2.cooldown_reason = Some("test cooldown".into());

    let targets = vec![t1, t2];
    let results = run_fan_out_combo_tests(
        &state,
        10,
        targets,
        Some(tx.subscribe()),
        openproxy_types::ids::ApiKeyId(10),
    )
    .await
    .expect("fan out failed");

    assert_eq!(results.len(), 2);
    assert_eq!(results[0]["target_id"], 101);
    assert_eq!(results[0]["skipped"], true);
    assert_eq!(results[1]["target_id"], 102);
    assert_eq!(results[1]["skipped"], true);
}
