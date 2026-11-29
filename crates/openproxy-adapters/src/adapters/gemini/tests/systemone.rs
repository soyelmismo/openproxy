//! Unit tests for the Gemini Decisions API (SystemOne) integration:
//! discovery pagination, URL building, request serialization and
//! response translation.

use super::*;

#[test]
fn test_models_url_uses_page_size_1000() {
    // Google defaults ListModels to 50 items per page; `gemini-decision-1`
    // sits behind the first page. The adapter must request a larger page.
    let adapter = GeminiAdapter::new();
    let url = adapter.models_url().expect("gemini has a models_url");
    assert!(
        url.contains("pageSize=1000"),
        "models_url must pin pageSize=1000, got: {url}"
    );
}

#[test]
fn test_build_system_one_url_targets_decisions() {
    // Decision-only models are served by the Decisions API, not
    // `/v1beta/systemone` (which does not exist upstream).
    let adapter = GeminiAdapter::new();
    let url = adapter.build_system_one_url();
    assert!(
        url.ends_with("/v1beta/decisions"),
        "systemone url must target the decisions endpoint, got: {url}"
    );
}

#[test]
fn test_format_system_one_request_payload() {
    let adapter = GeminiAdapter::new();
    let mut questions = std::collections::BTreeMap::new();
    questions.insert(
        "priority".to_string(),
        openproxy_types::systemone::SystemOneQuestion {
            question_type: openproxy_types::systemone::SystemOneQuestionType::Choice,
            instructions: "Pick the highest-priority item".into(),
            criteria: Some(serde_json::json!({"scale": ["low", "high"]})),
            options: Some(vec!["ignored".into()]),
        },
    );
    questions.insert(
        "clarity".to_string(),
        openproxy_types::systemone::SystemOneQuestion {
            question_type: openproxy_types::systemone::SystemOneQuestionType::Score,
            instructions: "Rate clarity".into(),
            criteria: None,
            options: None,
        },
    );
    questions.insert(
        "status".to_string(),
        openproxy_types::systemone::SystemOneQuestion {
            question_type: openproxy_types::systemone::SystemOneQuestionType::Choice,
            instructions: "Classify status".into(),
            criteria: None,
            options: Some(vec!["ok".into(), "down".into()]),
        },
    );
    let req = openproxy_types::systemone::SystemOneRequest {
        state: serde_json::json!({ "ticket": "OPS-1", "summary": "db down" }),
        model: None,
        questions,
    };

    let body = adapter
        .format_system_one_request(&req, "gemini-decision-1")
        .expect("serialization must succeed");
    let payload: serde_json::Value = serde_json::from_slice(&body).expect("valid json body");

    assert_eq!(payload["model"], "gemini-decision-1");
    // Structured state is stringified into a single text input block.
    let input = payload["input"].as_array().expect("input array");
    assert_eq!(input.len(), 1);
    assert_eq!(input[0]["type"], "text");
    let text = input[0]["text"].as_str().expect("text input");
    assert!(text.contains("OPS-1") && text.contains("db down"));

    let qs = payload["questions"].as_object().expect("questions object");
    let priority = &qs["priority"];
    assert_eq!(priority["type"], "choice");
    assert_eq!(priority["instructions"], "Pick the highest-priority item");
    assert_eq!(priority["criteria"]["scale"][0], "low");
    assert_eq!(
        qs["status"]["criteria"],
        serde_json::json!({"ok": "ok", "down": "down"})
    );
    assert!(qs["status"].get("options").is_none());
    let clarity = &qs["clarity"];
    assert_eq!(clarity["type"], "score");
    assert!(clarity.get("criteria").is_none(), "absent criteria omitted");
}

#[test]
fn test_translate_system_one_response_full() {
    let adapter = GeminiAdapter::new();
    let upstream = serde_json::json!({
        "answers": {
            "priority": {
                "type": "choice",
                "choice": "high",
                "confidence": 0.82,
                "probabilities": { "low": 0.1, "high": 0.9 }
            },
            "clarity": { "type": "score", "score": 0.75, "confidence": 0.9 }
        },
        "usage": {
            "total_tokens": 512,
            "input_tokens_by_modality": [
                { "modality": "text", "tokens": 500 },
                { "modality": "image", "tokens": 12 }
            ]
        }
    });

    let resp = adapter
        .translate_system_one_response(upstream)
        .expect("translation must succeed");

    assert_eq!(resp.answers.len(), 2);
    let priority = &resp.answers["priority"];
    assert_eq!(priority.choice.as_deref(), Some("high"));
    assert_eq!(priority.confidence, Some(0.82));
    let clarity = &resp.answers["clarity"];
    assert_eq!(clarity.score, Some(0.75));

    // Google's per-modality input tokens are summed into `input_tokens`;
    // output stays 0 because decisions return structured answers.
    let usage = resp.usage.expect("usage present");
    assert_eq!(usage.input_tokens, 512);
    assert_eq!(usage.output_tokens, 0);
    assert_eq!(usage.total_tokens, Some(512));
}

#[test]
fn test_translate_system_one_response_usage_total_fallback() {
    let adapter = GeminiAdapter::new();
    let upstream = serde_json::json!({
        "answers": { "noul_q": { "type": "noul", "noul": 0.5 } },
        "usage": { "total_tokens": 97 }
    });
    let resp = adapter
        .translate_system_one_response(upstream)
        .expect("translation must succeed");
    let usage = resp.usage.expect("usage present");
    assert_eq!(usage.input_tokens, 97, "falls back to total_tokens");
    assert_eq!(usage.total_tokens, Some(97));
}

#[test]
fn test_translate_system_one_response_missing_answers_errors() {
    let adapter = GeminiAdapter::new();
    let upstream = serde_json::json!({ "usage": { "total_tokens": 1 } });
    let err = adapter
        .translate_system_one_response(upstream)
        .expect_err("missing answers must be a parse error");
    assert!(
        format!("{err}").contains("answers"),
        "error should mention missing answers, got: {err}"
    );
}

#[test]
fn test_translate_system_one_response_non_object_errors() {
    let adapter = GeminiAdapter::new();
    let err = adapter
        .translate_system_one_response(serde_json::json!([1, 2, 3]))
        .expect_err("array payload must be a parse error");
    assert!(format!("{err}").contains("expected object"), "got: {err}");
}

/// Regression (2026-11-28): the enum wrapper
/// `ProviderAdapterEnum::translate_system_one_response` inherited the trait
/// default (pass-through `serde_json::from_value`) instead of dispatching to
/// the Gemini override, so Google's Decisions usage block
/// (`{"total_tokens": N, "input_tokens_by_modality": [...]}`) was dropped and
/// production usage rows recorded `prompt_tokens = 0`. The enum must dispatch
/// exactly like the direct adapter call.
#[test]
fn test_enum_dispatch_translate_system_one_response_usage() {
    use crate::adapters::ProviderAdapterEnum;

    let adapter = ProviderAdapterEnum::from_provider_id("gemini").expect("gemini builtin");
    let upstream = serde_json::json!({
        "answers": {
            "status": {
                "type": "choice",
                "choice": "ok",
                "confidence": 0.92,
                "probabilities": { "error": 0.08, "ok": 0.92 }
            }
        },
        "usage": {
            "total_tokens": 100,
            "input_tokens_by_modality": [
                { "modality": "text", "tokens": 100 }
            ]
        }
    });

    let resp = adapter
        .translate_system_one_response(upstream)
        .expect("enum dispatch must route to the gemini override");
    let usage = resp.usage.expect("usage present after enum dispatch");
    assert_eq!(
        usage.input_tokens, 100,
        "input_tokens must survive enum dispatch"
    );
    assert_eq!(usage.output_tokens, 0);
    assert_eq!(usage.total_tokens, Some(100));
}
