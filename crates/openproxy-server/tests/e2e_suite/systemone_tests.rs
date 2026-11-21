#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::harness::TestHarness;
use axum::body::Body;
use axum::http::{Method, StatusCode};
use openproxy_core::admin::{self, AddTargetInput, CreateComboInput, CreateCustomModelInput};
use openproxy_core::usage;
use serde_json::json;
use std::time::Duration;

#[test]
fn test_systemone_direct_call_success_and_records_usage() {
    crate::run_with_big_stack(test_systemone_direct_call_success_and_records_usage_body);
}

async fn test_systemone_direct_call_success_and_records_usage_body() {
    let harness = TestHarness::new().await;

    {
        let w = harness.db_pool.writer();
        admin::create_custom_model(
            &w,
            CreateCustomModelInput {
                provider_id: harness.provider_id.as_str().into(),
                model_id: "mock-jev".into(),
                display_name: Some("Mock Jev".into()),
                target_format: "systemone".into(),
                ttl_seconds: 3600,
                model_type: Some("decision".into()),
            },
        )
        .expect("create mock-jev model");
    }

    let payload = json!({
        "model": "mock-prov/mock-jev",
        "state": "The user wants a fast and simple calculation.",
        "questions": {
            "intent": {
                "type": "choice",
                "instructions": "Determine intent",
                "options": ["fast_math", "deep_reasoning"]
            },
            "notes": {
                "type": "noul",
                "instructions": "Additional notes"
            }
        }
    });

    let (status, resp) = harness.client_systemone_call(payload).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "direct systemone call should return 200: {resp}"
    );

    assert!(resp.get("answers").is_some());
    let answers = resp["answers"].as_object().expect("answers map");
    assert!(answers.contains_key("intent"));
    assert_eq!(answers["intent"]["choice"], "fast_math");
    assert_eq!(answers["intent"]["probabilities"]["fast_math"], 0.98);
    assert_eq!(answers["notes"]["response"], "mock answer");

    let usage = resp["usage"].as_object().expect("usage object");
    assert_eq!(usage["input_tokens"], 15);
    assert_eq!(usage["output_tokens"], 5);
    assert_eq!(usage["total_tokens"], 20);

    let r = harness.db_pool.reader();
    let rows = usage::recent_desc(&r, 10).expect("query recent usage");
    assert!(
        !rows.is_empty(),
        "a usage row should be recorded for systemone"
    );
    let last = &rows[0];
    assert_eq!(last.status_code, 200);
    assert_eq!(last.upstream_model_id, "mock-jev");
    assert_eq!(last.prompt_tokens, Some(15));
    assert_eq!(last.completion_tokens, Some(5));
}

#[test]
fn test_systemone_missing_auth_returns_unauthorized() {
    crate::run_with_big_stack(test_systemone_missing_auth_returns_unauthorized_body);
}

async fn test_systemone_missing_auth_returns_unauthorized_body() {
    let harness = TestHarness::new().await;

    let payload = json!({
        "model": "mock-prov/mock-jev",
        "state": "test prompt",
        "questions": {
            "choice": {
                "type": "choice",
                "instructions": "Make choice",
                "options": ["a", "b"]
            }
        }
    });

    let req = axum::http::Request::builder()
        .method(Method::POST)
        .uri("/v1/systemone")
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .body(Body::from(payload.to_string()))
        .expect("build request");

    let (status, _) = harness.oneshot_json(req).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[test]
fn test_systemone_upstream_error_handling() {
    crate::run_with_big_stack(test_systemone_upstream_error_handling_body);
}

async fn test_systemone_upstream_error_handling_body() {
    let harness = TestHarness::new().await;

    {
        let w = harness.db_pool.writer();
        admin::create_custom_model(
            &w,
            CreateCustomModelInput {
                provider_id: harness.provider_id.as_str().into(),
                model_id: "mock-jev-err".into(),
                display_name: Some("Mock Jev Err".into()),
                target_format: "systemone".into(),
                ttl_seconds: 3600,
                model_type: Some("decision".into()),
            },
        )
        .expect("create mock-jev-err model");
    }

    harness.mock_handle.set_error(
        StatusCode::BAD_GATEWAY,
        Some("{\"error\": \"mock gateway error\"}"),
    );

    let payload = json!({
        "model": "mock-prov/mock-jev-err",
        "state": "error test",
        "questions": {
            "cat": {
                "type": "choice",
                "instructions": "Classify",
                "options": ["x", "y"]
            }
        }
    });

    let (status, _) = harness.client_systemone_call(payload).await;
    assert!(
        status.is_server_error() || status.is_client_error(),
        "should return error status"
    );

    harness.mock_handle.clear_error();
}

#[test]
fn test_combo_decision_routing_simple_vs_complex() {
    crate::run_with_big_stack(test_combo_decision_routing_simple_vs_complex_body);
}

async fn test_combo_decision_routing_simple_vs_complex_body() {
    let harness = TestHarness::new().await;

    {
        let w = harness.db_pool.writer();
        admin::create_custom_model(
            &w,
            CreateCustomModelInput {
                provider_id: harness.provider_id.as_str().into(),
                model_id: "mock-decision-model".into(),
                display_name: Some("Decision Jev".into()),
                target_format: "systemone".into(),
                ttl_seconds: 3600,
                model_type: Some("decision".into()),
            },
        )
        .expect("create decision model");

        let fast_row_id = admin::create_custom_model(
            &w,
            CreateCustomModelInput {
                provider_id: harness.provider_id.as_str().into(),
                model_id: "mock-fast".into(),
                display_name: Some("Fast Model".into()),
                target_format: "openai".into(),
                ttl_seconds: 3600,
                model_type: Some("chat".into()),
            },
        )
        .expect("create mock-fast");

        let deep_row_id = admin::create_custom_model(
            &w,
            CreateCustomModelInput {
                provider_id: harness.provider_id.as_str().into(),
                model_id: "mock-deep".into(),
                display_name: Some("Deep Model".into()),
                target_format: "openai".into(),
                ttl_seconds: 3600,
                model_type: Some("chat".into()),
            },
        )
        .expect("create mock-deep");

        let combo_id = admin::create_combo(
            &w,
            &CreateComboInput {
                name: "smart-combo".into(),
                strategy: "priority".into(),
                race_size: None,
                priority_mode: Some("decision".into()),
                decision_model: Some(format!("{}/mock-decision-model", harness.provider_id)),
                decision_timeout_ms: Some(500),
                pricing_input_per_1m: None,
                pricing_output_per_1m: None,
                pricing_cached_per_1m: None,
                pricing_schedule: None,
                timeout_overrides: None,
                cooldown_mode: None,
                cooldown_base_secs: None,
                cooldown_max_secs: None,
                cooldown_factor: None,
                lkgp_exploration_rate: None,
                selection_window_secs: None,
            },
        )
        .expect("create combo");

        admin::add_target_to_combo(
            &w,
            combo_id,
            AddTargetInput {
                provider_id: harness.provider_id.as_str().into(),
                account_id: None,
                model_row_id: Some(fast_row_id),
                sub_combo_id: None,
                priority_order: 1,
                description: Some("Fast simple questions and casual conversation".into()),
                selected_accounts: None,
                client_profile: None,
            },
        )
        .expect("add fast target");

        admin::add_target_to_combo(
            &w,
            combo_id,
            AddTargetInput {
                provider_id: harness.provider_id.as_str().into(),
                account_id: None,
                model_row_id: Some(deep_row_id),
                sub_combo_id: None,
                priority_order: 2,
                description: Some("Complex deep coding in Rust and advanced architecture".into()),
                selected_accounts: None,
                client_profile: None,
            },
        )
        .expect("add deep target");
    }

    harness.mock_handle.clear_recorded_requests();

    let (status, resp) = harness
        .client_chat_call("smart-combo", "Hello, how is your day?", false)
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "chat call to combo should succeed: {resp}"
    );
    assert_eq!(resp["object"], "chat.completion");

    let rec = harness.mock_handle.recorded_requests();
    let chat_reqs: Vec<_> = rec
        .iter()
        .filter(|r| r.path.contains("chat/completions"))
        .collect();
    assert!(!chat_reqs.is_empty(), "must record chat upstream request");
    let model_dispatched = chat_reqs.last().unwrap().body["model"].as_str().unwrap();
    assert_eq!(
        model_dispatched, "mock-fast",
        "simple prompt must route to mock-fast"
    );

    harness.mock_handle.clear_recorded_requests();

    let (status, resp) = harness
        .client_chat_call("smart-combo", "Write a complex async parser in Rust", false)
        .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "chat call to combo should succeed: {resp}"
    );
    assert_eq!(resp["object"], "chat.completion");

    let rec2 = harness.mock_handle.recorded_requests();
    let chat_reqs2: Vec<_> = rec2
        .iter()
        .filter(|r| r.path.contains("chat/completions"))
        .collect();
    assert!(!chat_reqs2.is_empty(), "must record chat upstream request");
    let model_dispatched2 = chat_reqs2.last().unwrap().body["model"].as_str().unwrap();
    assert_eq!(
        model_dispatched2, "mock-deep",
        "complex prompt must route to mock-deep"
    );
}

#[test]
fn test_combo_decision_fallback_on_timeout() {
    crate::run_with_big_stack(test_combo_decision_fallback_on_timeout_body);
}

async fn test_combo_decision_fallback_on_timeout_body() {
    let harness = TestHarness::new().await;

    {
        let w = harness.db_pool.writer();
        admin::create_custom_model(
            &w,
            CreateCustomModelInput {
                provider_id: harness.provider_id.as_str().into(),
                model_id: "mock-slow-jev".into(),
                display_name: Some("Slow Jev".into()),
                target_format: "systemone".into(),
                ttl_seconds: 3600,
                model_type: Some("decision".into()),
            },
        )
        .expect("create slow decision model");

        let default_row_id = admin::create_custom_model(
            &w,
            CreateCustomModelInput {
                provider_id: harness.provider_id.as_str().into(),
                model_id: "mock-default-model".into(),
                display_name: Some("Default Model".into()),
                target_format: "openai".into(),
                ttl_seconds: 3600,
                model_type: Some("chat".into()),
            },
        )
        .expect("create default model");

        let combo_id = admin::create_combo(
            &w,
            &CreateComboInput {
                name: "timeout-combo".into(),
                strategy: "priority".into(),
                race_size: None,
                priority_mode: Some("decision".into()),
                decision_model: Some(format!("{}/mock-slow-jev", harness.provider_id)),
                decision_timeout_ms: Some(50),
                pricing_input_per_1m: None,
                pricing_output_per_1m: None,
                pricing_cached_per_1m: None,
                pricing_schedule: None,
                timeout_overrides: None,
                cooldown_mode: None,
                cooldown_base_secs: None,
                cooldown_max_secs: None,
                cooldown_factor: None,
                lkgp_exploration_rate: None,
                selection_window_secs: None,
            },
        )
        .expect("create combo");

        admin::add_target_to_combo(
            &w,
            combo_id,
            AddTargetInput {
                provider_id: harness.provider_id.as_str().into(),
                account_id: None,
                model_row_id: Some(default_row_id),
                sub_combo_id: None,
                priority_order: 1,
                description: Some("Default target".into()),
                selected_accounts: None,
                client_profile: None,
            },
        )
        .expect("add target");
    }

    harness.mock_handle.set_delay(Duration::from_millis(250));

    let (status, resp) = harness
        .client_chat_call("timeout-combo", "Fallback check prompt", false)
        .await;

    assert_eq!(status, StatusCode::OK, "fallback should succeed: {resp}");
    assert_eq!(resp["object"], "chat.completion");

    harness.mock_handle.clear_delay();
}

#[test]
fn test_admin_model_tester_decision_model() {
    crate::run_with_big_stack(test_admin_model_tester_decision_model_body);
}

async fn test_admin_model_tester_decision_model_body() {
    let harness = TestHarness::new().await;

    let model_row_id = {
        let w = harness.db_pool.writer();
        admin::create_custom_model(
            &w,
            CreateCustomModelInput {
                provider_id: harness.provider_id.as_str().into(),
                model_id: "jev-test-model".into(),
                display_name: Some("Jev Test Model".into()),
                target_format: "systemone".into(),
                ttl_seconds: 3600,
                model_type: Some("decision".into()),
            },
        )
        .expect("create jev model")
    };

    harness.mock_handle.clear_recorded_requests();

    let (status, resp) = harness
        .admin_post(&format!("/admin/api/models/{model_row_id}/test"), json!({}))
        .await;

    assert_eq!(
        status,
        StatusCode::OK,
        "test endpoint should return 200: {resp}"
    );
    assert_eq!(resp["status"], 200);

    let debug = &resp["debug_payload"];
    assert!(
        debug["request_url"]
            .as_str()
            .unwrap()
            .contains("/systemone")
    );
    assert_eq!(debug["request_body"]["model"], "jev-test-model");
    assert!(debug["request_body"]["questions"]["status"].is_object());
    assert_eq!(debug["response_body"]["answers"]["status"]["choice"], "ok");

    let recorded = harness.mock_handle.recorded_requests();
    let sys_req = recorded
        .iter()
        .find(|r| r.path.contains("systemone"))
        .expect("must record /systemone request");
    assert_eq!(sys_req.body["model"], "jev-test-model");
}

#[test]
fn test_admin_model_tester_rejects_empty_dummy_completion() {
    crate::run_with_big_stack(test_admin_model_tester_rejects_empty_dummy_completion_body);
}

async fn test_admin_model_tester_rejects_empty_dummy_completion_body() {
    let harness = TestHarness::new().await;

    // Create a chat model
    let model_row_id = {
        let w = harness.db_pool.writer();
        admin::create_custom_model(
            &w,
            CreateCustomModelInput {
                provider_id: harness.provider_id.as_str().into(),
                model_id: "dummy-chat-model".into(),
                display_name: Some("Dummy Chat Model".into()),
                target_format: "openai".into(),
                ttl_seconds: 3600,
                model_type: Some("chat".into()),
            },
        )
        .expect("create dummy chat model")
    };

    // Configure mock to return 200 with content=null (exact dummy payload from xkiro/upstream)
    let dummy_response = json!({
        "id": "chatcmpl_dummy",
        "object": "chat.completion",
        "created": 1793873771,
        "model": "dummy-chat-model",
        "choices": [
            {
                "index": 0,
                "message": {
                    "role": "assistant",
                    "content": null
                },
                "finish_reason": "stop"
            }
        ],
        "usage": {
            "prompt_tokens": 5,
            "completion_tokens": 1,
            "total_tokens": 6
        }
    });

    let dummy_str = dummy_response.to_string();
    harness
        .mock_handle
        .set_custom_chat_response(Some(&dummy_str));

    let (status, resp) = harness
        .admin_post(&format!("/admin/api/models/{model_row_id}/test"), json!({}))
        .await;

    assert_eq!(
        status,
        StatusCode::OK,
        "HTTP call itself returns 200 JSON wrapper"
    );
    assert_eq!(
        resp["status"], 502,
        "test result status must be 502 due to dummy empty tokens: {resp}"
    );
    assert!(
        resp["error_msg"]
            .as_str()
            .unwrap_or_default()
            .contains("no real tokens"),
        "error_msg should explain that no real tokens were received: {resp}"
    );
}

#[test]
fn test_systemone_routing_supports_provider_prefixed_and_combo_models() {
    crate::run_with_big_stack(
        test_systemone_routing_supports_provider_prefixed_and_combo_models_body,
    );
}

async fn test_systemone_routing_supports_provider_prefixed_and_combo_models_body() {
    let harness = TestHarness::new().await;

    let _model_row_id = {
        let w = harness.db_pool.writer();
        let mid = admin::create_custom_model(
            &w,
            CreateCustomModelInput {
                provider_id: harness.provider_id.as_str().into(),
                model_id: "jev-routed".into(),
                display_name: Some("Jev Routed".into()),
                target_format: "systemone".into(),
                ttl_seconds: 3600,
                model_type: Some("decision".into()),
            },
        )
        .expect("create jev-routed model");

        let combo_id = admin::create_combo(
            &w,
            &CreateComboInput {
                name: "decision-combo".into(),
                strategy: "priority".into(),
                race_size: None,
                priority_mode: None,
                decision_model: None,
                decision_timeout_ms: None,
                pricing_input_per_1m: None,
                pricing_output_per_1m: None,
                pricing_cached_per_1m: None,
                pricing_schedule: None,
                timeout_overrides: None,
                cooldown_mode: None,
                cooldown_base_secs: None,
                cooldown_max_secs: None,
                cooldown_factor: None,
                lkgp_exploration_rate: None,
                selection_window_secs: None,
            },
        )
        .expect("create decision-combo");

        admin::add_target_to_combo(
            &w,
            combo_id,
            AddTargetInput {
                provider_id: harness.provider_id.as_str().into(),
                account_id: None,
                model_row_id: Some(mid),
                sub_combo_id: None,
                priority_order: 1,
                description: None,
                selected_accounts: None,
                client_profile: None,
            },
        )
        .expect("add target to combo");

        mid
    };

    let sample_payload = |model_name: &str| {
        json!({
            "model": model_name,
            "state": "System is operational and performing tasks.",
            "questions": {
                "health": {
                    "type": "choice",
                    "instructions": "Verify health status",
                    "criteria": {
                        "ok": "System is operational",
                        "error": "System has failed"
                    }
                }
            }
        })
    };

    let provider_model = format!("{}/jev-routed", harness.provider_id);
    let (status1, resp1) = harness
        .client_systemone_call(sample_payload(&provider_model))
        .await;
    assert_eq!(
        status1,
        StatusCode::OK,
        "provider/model systemone call should return 200: {resp1}"
    );
    assert_eq!(resp1["answers"]["health"]["choice"], "ok");

    let (status2, resp2) = harness
        .client_systemone_call(sample_payload("decision-combo"))
        .await;
    assert_eq!(
        status2,
        StatusCode::OK,
        "combo systemone call should return 200: {resp2}"
    );
    assert_eq!(resp2["answers"]["health"]["choice"], "ok");

    let r = harness.db_pool.reader();
    let rows = usage::recent_desc(&r, 10).expect("fetch usage");
    let combo_row = rows
        .iter()
        .find(|r| r.upstream_model_id == "jev-routed")
        .expect("must record usage row for jev-routed");
    assert_eq!(combo_row.status_code, 200);
    assert_eq!(
        combo_row.endpoint_kind,
        openproxy_types::EndpointKind::SystemOne
    );
}
