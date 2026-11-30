use super::harness::TestHarness;
use axum::http::StatusCode;
use serde_json::json;
use std::time::Duration;

async fn combo(h: &TestHarness, name: &str, strategy: &str, models: &[&str]) -> String {
    let (status, value) = h
        .admin_post(
            "/admin/api/combos",
            json!({
                "name": name, "strategy": strategy, "pricing_input_per_1m": 0,
                "pricing_output_per_1m": 0, "pricing_cached_per_1m": 0,
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    let path = format!("/admin/api/combos/{}", value["id"].as_i64().unwrap());
    let (status, rows) = h.admin_get("/admin/api/models").await;
    assert_eq!(status, StatusCode::OK);
    for (order, model) in models.iter().enumerate() {
        let row = rows
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["provider_id"] == "mock-prov" && r["model_id"] == *model)
            .unwrap();
        let id = row.get("row_id").or_else(|| row.get("id")).unwrap();
        let (status, target) = h
            .admin_post(
                &format!("{path}/targets"),
                json!({
                    "provider_id": "mock-prov", "model_row_id": id, "priority_order": order + 1,
                }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{target}");
    }
    path
}

#[test]
fn combo_timeout_rotation_is_opt_in_and_reset_is_live() {
    crate::run_with_big_stack(rotation_is_opt_in_and_reset_is_live);
}

async fn rotation_is_opt_in_and_reset_is_live() {
    let h = TestHarness::new().await;
    let path = combo(&h, "rotation-budget", "shuffle", &[&h.model_id]).await;
    let control = combo(&h, "inherited-budget", "shuffle", &[&h.model_id]).await;
    let policy = json!({"rotation_budget_ms": 200});
    let (status, body) = h
        .admin_patch(&path, json!({"timeout_overrides": policy}))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(h.admin_get(&path).await.1["timeout_overrides"], policy);
    assert!(h.admin_get(&control).await.1["timeout_overrides"].is_null());

    h.mock_handle.set_delay(Duration::from_millis(700));
    let call = |model, stream| {
        h.client_chat_raw(json!({
            "model": model, "stream": stream, "messages": [{"role":"user", "content":"Hello"}],
        }))
    };
    let (status, _, body) = call("combo:rotation-budget", false).await;
    assert_eq!(
        status,
        StatusCode::GATEWAY_TIMEOUT,
        "{}",
        String::from_utf8_lossy(&body)
    );
    let (status, _, body) = call("combo:rotation-budget", true).await;
    let wire = String::from_utf8_lossy(&body);
    assert_eq!(status, StatusCode::GATEWAY_TIMEOUT, "{wire}");
    assert!(
        wire.contains("watchdog_timeout") && !wire.contains("[DONE]"),
        "{wire}"
    );
    assert_eq!(
        call("combo:inherited-budget", false).await.0,
        StatusCode::OK
    );
    assert_eq!(call("mock-prov/mock-gpt-4", false).await.0, StatusCode::OK);
    let (status, body) = h
        .admin_patch(&path, json!({"timeout_overrides": null}))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(h.admin_get(&path).await.1["timeout_overrides"].is_null());
    assert_eq!(call("combo:rotation-budget", false).await.0, StatusCode::OK);
}

#[test]
fn combo_timeout_ttft_rotates_without_retrying_the_slow_target() {
    crate::run_with_big_stack(ttft_rotates_without_retrying_the_slow_target);
}

async fn ttft_rotates_without_retrying_the_slow_target() {
    let h = TestHarness::new().await;
    let (status, model) = h
        .admin_post(
            "/admin/api/models/custom",
            json!({
                "provider_id": "mock-prov", "model_id": "mock-claude",
                "target_format": "openai", "ttl_seconds": 3600, "model_type": "chat",
            }),
        )
        .await;
    assert!(status.is_success(), "{model}");
    let path = combo(
        &h,
        "ttft-fallback",
        "priority",
        &[&h.model_id, "mock-claude"],
    )
    .await;
    let (status, body) = h
        .admin_patch(
            &path,
            json!({
                "timeout_overrides": {"ttft_ms": 300, "rotation_budget_ms": 2000},
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    h.mock_handle
        .set_model_delay(&h.model_id, Duration::from_secs(3));

    let (status, _, body) = h
        .client_chat_raw(json!({
            "model": "combo:ttft-fallback", "stream": true,
            "messages": [{"role":"user", "content":"Hello"}],
        }))
        .await;
    let wire = String::from_utf8_lossy(&body);
    assert_eq!(status, StatusCode::OK, "{wire}");
    assert!(
        wire.contains("from mock!") && wire.contains("[DONE]"),
        "{wire}"
    );
    let requests = h.mock_handle.recorded_requests();
    let attempts = requests
        .iter()
        .map(|req| req.body["model"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(attempts, [h.model_id.as_str(), "mock-claude"]);
}
