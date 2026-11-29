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

#[test]
fn test_long_choice_ids_round_trip_without_colliding_or_leaking() {
    use crate::adapters::ProviderAdapterEnum;
    use serde_json::{Value, json};

    let gemini = ProviderAdapterEnum::from_provider_id("gemini").unwrap();
    let typesafe = ProviderAdapterEnum::from_provider_id("typesafe").unwrap();
    let shared_prefix = "é".repeat(128);
    let first_id = format!("{shared_prefix}a");
    let second_id = format!("{shared_prefix}b");
    let other_id = "z".repeat(129);
    let explicit = json!({
        (&first_id): "First route",
        (&second_id): "Second route",
        (&shared_prefix): "Exactly 128 characters",
        "op_00000000": "Existing short ID",
    });
    let request: SystemOneRequest = serde_json::from_value(json!({
        "state": "test",
        "questions": {
            "routing": {"criteria": explicit, "options": ["ignored"]},
            "secondary": {"options": [other_id, "normal"]},
            "numeric": {"type": "score", "options": [first_id, second_id]},
            "yes_no": {"type": "noul", "criteria": {"true": first_id}}
        }
    }))
    .unwrap();

    let prepared = gemini
        .prepare_system_one_request(&request, "gemini-decision-1")
        .unwrap();
    let wire: Value = serde_json::from_slice(&prepared.body).unwrap();
    let criteria = wire["questions"]["routing"]["criteria"]
        .as_object()
        .unwrap();
    assert_eq!(criteria.len(), 4);
    assert_eq!(criteria[&shared_prefix], "Exactly 128 characters");
    assert_eq!(criteria["op_00000000"], "Existing short ID");
    assert!(criteria.keys().all(|id| id.chars().count() <= 128));
    let first_wire_id = criteria
        .iter()
        .find(|(_, value)| **value == "First route")
        .unwrap()
        .0;
    let second_wire_id = criteria
        .iter()
        .find(|(_, value)| **value == "Second route")
        .unwrap()
        .0;
    assert!(first_wire_id.is_ascii() && second_wire_id.is_ascii());
    assert_ne!(first_wire_id, second_wire_id);
    let other_wire_id = wire["questions"]["secondary"]["criteria"]
        .as_object()
        .unwrap()
        .iter()
        .find(|(_, value)| value.as_str() == Some(other_id.as_str()))
        .unwrap()
        .0;
    assert_ne!(other_wire_id, &other_id);
    assert_eq!(
        wire["questions"]["numeric"]["criteria"],
        json!([first_id, second_id])
    );
    assert_eq!(
        wire["questions"]["yes_no"]["criteria"],
        json!({"true": first_id})
    );

    let upstream = json!({"answers": {
        "routing": {
            "type": "choice", "choice": first_wire_id, "confidence": 0.95,
            "probabilities": {(first_wire_id): 0.79, (second_wire_id): 0.19, "op_00000000": 0.01, (&shared_prefix): 0.01},
            "legend": {(first_wire_id): "First route"}
        },
        "secondary": {"choice": other_wire_id, "probabilities": {(other_wire_id): 0.8, "normal": 0.2}},
        "numeric": {"type": "score", "score": 0.9, "legend": {"0": "low", "1": "high"}},
        "yes_no": {"type": "noul", "noul": 0.9}
    }});
    let mut response = gemini.translate_system_one_response(upstream).unwrap();
    prepared.choice_ids.restore(&mut response).unwrap();
    response.validate_answers(&request).unwrap();
    let answers = serde_json::to_value(response).unwrap();
    assert_eq!(
        answers["answers"]["routing"],
        json!({
            "type": "choice", "choice": first_id, "confidence": 0.95,
            "probabilities": {(&first_id): 0.79, (&second_id): 0.19, "op_00000000": 0.01, (&shared_prefix): 0.01},
            "legend": {(&first_id): "First route"}
        })
    );
    assert_eq!(answers["answers"]["secondary"]["choice"], other_id);
    assert_eq!(
        answers["answers"]["secondary"]["probabilities"][&other_id],
        0.8
    );
    assert_eq!(
        answers["answers"]["numeric"]["legend"],
        json!({"0": "low", "1": "high"})
    );

    let legacy = typesafe
        .prepare_system_one_request(&request, "jev-latest")
        .unwrap();
    let wire: Value = serde_json::from_slice(&legacy.body).unwrap();
    assert_eq!(wire["questions"]["routing"]["criteria"], explicit);
    assert_eq!(
        wire["questions"]["secondary"]["criteria"],
        json!({(&other_id): other_id, "normal": "normal"})
    );
}

#[test]
fn test_unknown_remapped_choice_ids_are_rejected() {
    use serde_json::json;

    let gemini = GeminiAdapter::new();
    let id = "x".repeat(129);
    let request = serde_json::from_value(json!({
        "state": "test",
        "questions": {"routing": {"options": [&id, "short"]}}
    }))
    .unwrap();
    let prepared = gemini
        .prepare_system_one_request(&request, "gemini-decision-1")
        .unwrap();
    for answer in [
        json!({"choice": &id}),
        json!({"choice": "op_unknown"}),
        json!({"choice": "short", "probabilities": {"op_unknown": 0.1}}),
        json!({"choice": "short", "legend": {"op_unknown": "unknown"}}),
    ] {
        let mut response = gemini
            .translate_system_one_response(json!({"answers": {"routing": answer}}))
            .unwrap();
        let error = prepared.choice_ids.restore(&mut response).unwrap_err();
        assert!(error.to_string().contains("unknown choice ID"));
    }
}
