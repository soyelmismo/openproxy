use super::*;

#[tokio::test]
async fn put_maintenance_config_persists_retention_days_and_reloads() {
    let (state, _temp_dir) = crate::handlers::admin::proxies::tests::create_test_state().await;
    let Json(resp) = put_maintenance_config(
        State(state.clone()),
        Json(serde_json::json!({
            "usage_retention_days": 14,
            "usage_daily_rollup_retention_days": 365
        })),
    )
    .await
    .expect("put_maintenance_config should succeed");

    assert_eq!(resp["updated"], true);
    assert_eq!(resp["config"]["usage_retention_days"], 14);
    assert_eq!(resp["config"]["usage_daily_rollup_retention_days"], 365);

    // Verify persisted rows in app_config
    {
        let r = state.db_pool().reader();
        assert_eq!(
            core_db::app_config::load_usage_retention_days_from_db(&r).unwrap(),
            Some(14)
        );
        assert_eq!(
            core_db::app_config::load_usage_daily_rollup_retention_days_from_db(&r).unwrap(),
            Some(365)
        );
    }

    // Reset in-memory state to defaults and confirm reload_runtime_config restores persisted values
    state.set_maintenance_config(openproxy_types::config::MaintenanceConfig::default());
    assert_eq!(state.maintenance_config().usage_retention_days, 7);
    assert_eq!(state.maintenance_config().usage_daily_rollup_retention_days, 180);

    {
        let r = state.db_pool().reader();
        state.reload_runtime_config(&r);
    }
    let Json(got) = get_maintenance_config(State(state.clone()))
        .await
        .expect("get_maintenance_config should succeed");
    assert_eq!(got["usage_retention_days"], 14);
    assert_eq!(got["usage_daily_rollup_retention_days"], 365);
}
