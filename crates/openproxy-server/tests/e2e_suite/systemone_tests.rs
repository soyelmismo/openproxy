#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::harness::{RecordedRequest, TestHarness};
use axum::body::Body;
use axum::http::{Method, StatusCode};
use openproxy_core::admin;
use openproxy_core::usage;
use serde_json::json;
use std::time::Duration;

#[path = "systemone_choice_ids.rs"]
mod choice_ids;
#[path = "systemone_fixture.rs"]
mod fixture;

use fixture::{
    FALLBACK_MODEL, GEMINI_MODEL, assert_gemini_request, create_model, create_named_model,
    gemini_decision_response, gemini_harness, priority_combo, public_gemini_combo,
    public_gemini_payload, target, valid_gemini_answers,
};

#[test]
fn test_systemone_direct_call_success_and_records_usage() {
    crate::run_with_big_stack(test_systemone_direct_call_success_and_records_usage_body);
}

async fn test_systemone_direct_call_success_and_records_usage_body() {
    let harness = TestHarness::new().await;

    {
        let w = harness.db_pool.writer();
        create_named_model(
            &w,
            &harness.provider_id,
            "mock-jev",
            Some("Mock Jev"),
            "systemone",
            "decision",
        );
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
        create_named_model(
            &w,
            &harness.provider_id,
            "mock-jev-err",
            Some("Mock Jev Err"),
            "systemone",
            "decision",
        );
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
        create_named_model(
            &w,
            &harness.provider_id,
            "mock-decision-model",
            Some("Decision Jev"),
            "systemone",
            "decision",
        );

        let fast_row_id = create_named_model(
            &w,
            &harness.provider_id,
            "mock-fast",
            Some("Fast Model"),
            "openai",
            "chat",
        );

        let deep_row_id = create_named_model(
            &w,
            &harness.provider_id,
            "mock-deep",
            Some("Deep Model"),
            "openai",
            "chat",
        );

        let combo_id = admin::create_combo(
            &w,
            &priority_combo(
                "smart-combo",
                Some((format!("{}/mock-decision-model", harness.provider_id), 500)),
            ),
        )
        .expect("create combo");

        admin::add_target_to_combo(
            &w,
            combo_id,
            target(
                &harness.provider_id,
                fast_row_id,
                1,
                Some("Fast simple questions and casual conversation"),
            ),
        )
        .expect("add fast target");

        admin::add_target_to_combo(
            &w,
            combo_id,
            target(
                &harness.provider_id,
                deep_row_id,
                2,
                Some("Complex deep coding in Rust and advanced architecture"),
            ),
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
        create_named_model(
            &w,
            &harness.provider_id,
            "mock-slow-jev",
            Some("Slow Jev"),
            "systemone",
            "decision",
        );

        let default_row_id = create_named_model(
            &w,
            &harness.provider_id,
            "mock-default-model",
            Some("Default Model"),
            "openai",
            "chat",
        );

        let combo_id = admin::create_combo(
            &w,
            &priority_combo(
                "timeout-combo",
                Some((format!("{}/mock-slow-jev", harness.provider_id), 50)),
            ),
        )
        .expect("create combo");

        admin::add_target_to_combo(
            &w,
            combo_id,
            target(
                &harness.provider_id,
                default_row_id,
                1,
                Some("Default target"),
            ),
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
        create_named_model(
            &w,
            &harness.provider_id,
            "jev-test-model",
            Some("Jev Test Model"),
            "systemone",
            "decision",
        )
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
        create_named_model(
            &w,
            &harness.provider_id,
            "dummy-chat-model",
            Some("Dummy Chat Model"),
            "openai",
            "chat",
        )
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
        let mid = create_named_model(
            &w,
            &harness.provider_id,
            "jev-routed",
            Some("Jev Routed"),
            "systemone",
            "decision",
        );

        let combo_id = admin::create_combo(&w, &priority_combo("decision-combo", None))
            .expect("create decision-combo");

        admin::add_target_to_combo(&w, combo_id, target(&harness.provider_id, mid, 1, None))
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

#[test]
fn test_systemone_public_combo_uses_gemini_first_and_records_tokens() {
    crate::run_with_big_stack(|| async {
        let harness = public_gemini_combo().await;
        let answers = valid_gemini_answers();
        harness
            .mock_handle
            .set_decisions_response(gemini_decision_response(answers.clone()));
        let payload = public_gemini_payload();
        let (status, response) = harness.client_systemone_call(payload.clone()).await;
        assert_eq!(status, StatusCode::OK, "Gemini combo response: {response}");
        assert_eq!(response["answers"], answers);
        assert_eq!(
            response["usage"],
            json!({"input_tokens": 73, "output_tokens": 0, "total_tokens": 73})
        );

        let requests = harness.mock_handle.recorded_requests();
        let [request] = requests.as_slice() else {
            panic!("only Gemini may be called: {requests:?}")
        };
        assert_gemini_request(request);
        assert_eq!(
            request.body["input"],
            json!([{"type": "text", "text": payload["state"].to_string()}])
        );
        assert!(request.body.get("state").is_none());
        assert_eq!(
            request.body["questions"],
            json!({
                "urgency": {"type": "choice", "instructions": "Classify urgency", "criteria": {"normal": "normal", "urgent": "urgent"}},
                "impact": {"type": "score", "instructions": "Rate impact", "criteria": ["low", "high"]},
                "certainty": {"type": "noul", "instructions": "Assess certainty"}
            })
        );

        let rows = usage::recent_desc(&harness.db_pool.reader(), 10).expect("read usage");
        let row = rows
            .iter()
            .find(|row| row.upstream_model_id == GEMINI_MODEL)
            .expect("Gemini usage");
        assert_eq!(row.provider_id.as_str(), "gemini");
        assert_eq!(row.endpoint_kind, openproxy_types::EndpointKind::SystemOne);
        assert_eq!(row.status_code, 200);
        assert_eq!(
            (row.prompt_tokens, row.completion_tokens),
            (Some(73), Some(0))
        );
    });
}

#[test]
fn test_systemone_public_combo_records_original_upstream_http_failure() {
    crate::run_with_big_stack(|| async {
        let harness = public_gemini_combo().await;
        *harness.mock_handle.0.decisions_error.lock() = Some(StatusCode::FORBIDDEN);
        let (status, _) = harness.client_systemone_call(public_gemini_payload()).await;
        assert_eq!(status, StatusCode::OK);

        let rows = usage::recent_desc(&harness.db_pool.reader(), 10).expect("read usage");
        let gemini = rows
            .iter()
            .find(|row| row.provider_id.as_str() == "gemini")
            .unwrap();
        assert_eq!(
            gemini.status_code, 403,
            "do not replace upstream 403 with mapped 401"
        );
        assert_eq!(gemini.error_message.as_deref(), Some("auth"));
        assert!(gemini.request_body_json.is_none());
        assert!(gemini.response_body_json.is_none());
        assert!(!gemini.credits_debited);
    });
}

#[test]
fn test_systemone_public_combo_rejects_invalid_gemini_answers_and_falls_back() {
    crate::run_with_big_stack(|| async {
        for (case, key, answer) in [
            ("wrong question key", "urgency", None),
            (
                "wrong type",
                "impact",
                Some(json!({"type": "choice", "score": 0.8})),
            ),
            ("missing choice", "urgency", Some(json!({"type": "choice"}))),
            ("missing score", "impact", Some(json!({"type": "score"}))),
            (
                "missing noul",
                "certainty",
                Some(json!({"type": "noul", "response": "not a numeric answer"})),
            ),
        ] {
            // A fresh breaker ensures each invalid payload reaches Gemini.
            let harness = public_gemini_combo().await;
            let mut answers = valid_gemini_answers();
            if let Some(answer) = answer {
                answers[key] = answer;
            } else {
                let answer = answers.as_object_mut().unwrap().remove(key).unwrap();
                answers["unexpected"] = answer;
            }
            harness
                .mock_handle
                .set_decisions_response(gemini_decision_response(answers));
            let (status, response) = harness.client_systemone_call(public_gemini_payload()).await;
            assert_eq!(status, StatusCode::OK, "{case}: {response}");
            assert_eq!(response["answers"]["urgency"]["choice"], "normal", "{case}");
            assert_eq!(response["answers"]["impact"]["score"], 0.6, "{case}");
            assert_eq!(response["answers"]["certainty"]["noul"], 0.4, "{case}");
            assert_eq!(response["usage"]["input_tokens"], 15, "{case}");

            let requests = harness.mock_handle.recorded_requests();
            let [gemini, fallback] = requests.as_slice() else {
                panic!("{case}: expected Gemini then fallback: {requests:?}")
            };
            assert_gemini_request(gemini);
            assert_eq!(fallback.path, "/v1/systemone", "{case}");
            assert_eq!(fallback.body["model"], FALLBACK_MODEL, "{case}");

            let rows = usage::recent_desc(&harness.db_pool.reader(), 10).expect("read usage");
            let rows: Vec<_> = rows
                .iter()
                .filter(|row| row.endpoint_kind == openproxy_types::EndpointKind::SystemOne)
                .collect();
            let [winner, failed] = rows.as_slice() else {
                panic!("{case}: expected one row per attempt, got {rows:?}");
            };
            let client_response = openproxy_types::usage::USAGE_FLAG_CLIENT_RESPONSE;
            assert_eq!(failed.provider_id.as_str(), "gemini", "{case}");
            assert_eq!(failed.status_code, 502, "{case}");
            assert_eq!(failed.charged_units, None, "{case}");
            assert!(!failed.has_flag(client_response), "{case}");
            assert_eq!(winner.status_code, 200, "{case}");
            assert!(winner.has_flag(client_response), "{case}");
            assert_eq!(winner.request_id, failed.request_id, "{case}");
            assert_ne!(winner.trace_id, failed.trace_id, "{case}");
        }
    });
}

#[test]
fn test_systemone_internal_gemini_decision_promotes_lower_priority_chat_target() {
    crate::run_with_big_stack(|| async {
        let (harness, _) = gemini_harness().await;
        let first = create_model(&harness, "chat-first", "openai", "chat");
        let second = create_model(&harness, "chat-selected", "openai", "chat");
        let (first_target, selected_target) = {
            let w = harness.db_pool.writer();
            let combo = admin::create_combo(
                &w,
                &priority_combo(
                    "gemini-chat",
                    Some((format!("gemini/{GEMINI_MODEL}"), 1_000)),
                ),
            )
            .expect("create chat combo");
            let first = admin::add_target_to_combo(
                &w,
                combo,
                target(&harness.provider_id, first, 1, Some("Default route")),
            )
            .expect("add default chat target");
            let second = admin::add_target_to_combo(
                &w,
                combo,
                target(&harness.provider_id, second, 2, Some("Technical route")),
            )
            .expect("add technical chat target");
            (first.0.to_string(), second.0.to_string())
        };
        harness.mock_handle.set_decisions_response(gemini_decision_response(json!({
            "target_selection": {"type": "choice", "choice": selected_target, "confidence": 0.99}
        })));
        let (status, response) = harness
            .client_chat_call("gemini-chat", "Explain the parser", false)
            .await;
        assert_eq!(status, StatusCode::OK, "chat combo response: {response}");
        let requests = harness.mock_handle.recorded_requests();
        let [gemini, chat] = requests.as_slice() else {
            panic!("expected Gemini then selected chat: {requests:?}")
        };
        assert_gemini_request(gemini);
        assert!(
            gemini.body["input"][0]["text"]
                .as_str()
                .expect("input text")
                .contains("Explain the parser")
        );
        let question = &gemini.body["questions"]["target_selection"];
        assert_eq!(question["type"], "choice");
        assert_eq!(question["criteria"][first_target.as_str()], "Default route");
        assert_eq!(
            question["criteria"][selected_target.as_str()],
            "Technical route"
        );
        assert_eq!(chat.path, "/chat/completions");
        assert_eq!(chat.body["model"], "chat-selected");
    });
}
