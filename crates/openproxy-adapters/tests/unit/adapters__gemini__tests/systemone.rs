//! Unit tests for the Gemini Decisions API (SystemOne) integration:
//! discovery pagination, URL building, request serialization and
//! response translation.

use super::*;
use serde_json::{Value, json};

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
            criteria: Some(serde_json::json!({"low": "Low priority", "high": "High priority"})),
            options: Some(vec!["ignored".into()]),
        },
    );
    questions.insert(
        "clarity".to_string(),
        openproxy_types::systemone::SystemOneQuestion {
            question_type: openproxy_types::systemone::SystemOneQuestionType::Score,
            instructions: "Rate clarity".into(),
            criteria: Some(serde_json::json!(["unclear", "clear"])),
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
    assert_eq!(priority["criteria"]["low"], "Low priority");
    assert_eq!(
        qs["status"]["criteria"],
        serde_json::json!({"ok": "ok", "down": "down"})
    );
    assert!(qs["status"].get("options").is_none());
    let clarity = &qs["clarity"];
    assert_eq!(clarity["type"], "score");
    assert_eq!(clarity["criteria"], serde_json::json!(["unclear", "clear"]));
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
            "yes_no": {"type": "noul", "criteria": {"true": first_id, "false_description": "No"}}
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
        json!({"true_description": first_id, "false_description": "No"})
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
    prepared.response_context.restore(&mut response).unwrap();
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
        let error = prepared
            .response_context
            .restore(&mut response)
            .unwrap_err();
        assert!(error.to_string().contains("unknown choice ID"));
    }
}

fn prepare_questions(questions: Value) -> Result<PreparedSystemOneRequest> {
    let req = serde_json::from_value(json!({"state": "test", "questions": questions})).unwrap();
    GeminiAdapter::new().prepare_system_one_request(&req, "gemini-decision-1")
}

#[test]
fn test_validates_documented_criteria_shapes_and_limits() {
    for question in [
        json!({"type": "choice"}),
        json!({"criteria": ["a", "b"]}),
        json!({"criteria": {"a": "", "b": []}}),
        json!({"criteria": {}}),
        json!({"type": "score"}),
        json!({"type": "score", "criteria": {"0": "low", "1": "high"}}),
        json!({"type": "score", "criteria": ["low", ""]}),
        json!({"type": "noul", "criteria": {"false": 3}}),
        json!({"type": "noul", "criteria": {"true": "one", "true_description": "two"}}),
    ] {
        assert!(matches!(
            prepare_questions(json!({"q": question})),
            Err(CoreError::Validation(_))
        ));
    }
    for count in [0, 1, 2, 255, 256] {
        let options: Vec<_> = (0..count).map(|i| format!("option_{i}")).collect();
        assert_eq!(
            prepare_questions(json!({"q": {"type": "score", "options": options}})).is_ok(),
            (2..=255).contains(&count)
        );
        assert_eq!(
            prepare_questions(json!({"q": {"type": "choice", "options": options}})).is_ok(),
            (1..=255).contains(&count)
        );
    }
    for count in [0, 1, 1000, 1001] {
        let questions = (0..count)
            .map(|i| (format!("q{i}"), json!({"type": "noul"})))
            .collect();
        assert_eq!(
            prepare_questions(Value::Object(questions)).is_ok(),
            (1..=1000).contains(&count)
        );
    }
}

#[test]
fn test_question_and_option_key_rules_round_trip() {
    let allowed_name = "A".repeat(64);
    let disallowed_name = "A".repeat(65);
    let allowed_option = "🟢".repeat(128);
    let invalid_options = ["", " starts", "ends ", "tab\tbetween", "non\u{a0}ascii"];
    let mut choices = serde_json::Map::new();
    for id in invalid_options {
        choices.insert(id.to_string(), json!(""));
    }
    choices.insert(allowed_option.clone(), json!("Allowed"));
    choices.insert("internal space".into(), json!("Valid space"));
    let prepared = prepare_questions(json!({
        (&allowed_name): {"type": "noul"},
        "op_00000000": {"type": "noul"},
        (&disallowed_name): {"criteria": choices},
        "arbitrary / Ω": {"type": "noul"}
    }))
    .unwrap();
    let wire: Value = serde_json::from_slice(&prepared.body).unwrap();
    assert_eq!(wire["questions"][&allowed_name]["type"], "noul");
    assert_eq!(wire["questions"]["op_00000000"]["type"], "noul");
    let (question_alias, question) = wire["questions"]
        .as_object()
        .unwrap()
        .iter()
        .find(|(_, q)| q["type"] == "choice")
        .unwrap();
    assert_ne!(question_alias, &disallowed_name);
    let criteria = question["criteria"].as_object().unwrap();
    assert_eq!(criteria[&allowed_option], "Allowed");
    assert_eq!(criteria["internal space"], "Valid space");
    for id in invalid_options {
        let alias = criteria
            .iter()
            .find(|(key, value)| key.as_str() != id && value.as_str() == Some(id))
            .unwrap()
            .0;
        assert!(alias.is_ascii());
        let mut response = GeminiAdapter::new().translate_system_one_response(json!({"answers": {
            (question_alias): {"type": "choice", "choice": alias, "probabilities": {(alias): 1.0}}
        }})).unwrap();
        prepared.response_context.restore(&mut response).unwrap();
        let answer = &response.answers[&disallowed_name];
        assert_eq!(answer.choice.as_deref(), Some(id));
        assert_eq!(answer.probabilities.as_ref().unwrap()[id], 1.0);
    }
    let mut unknown = GeminiAdapter::new()
        .translate_system_one_response(json!({"answers": {
            "unexpected": {"type": "noul", "noul": 0.5}
        }}))
        .unwrap();
    assert!(prepared.response_context.restore(&mut unknown).is_err());
    let native = prepare_questions(json!({"q": {"options": ["a", "b"]}})).unwrap();
    let mut unknown = GeminiAdapter::new()
        .translate_system_one_response(json!({"answers": {
            "q": {"type": "choice", "choice": "c"}
        }}))
        .unwrap();
    assert!(native.response_context.restore(&mut unknown).is_err());
}

#[test]
fn test_usage_prefers_official_input_total_including_zero() {
    for (usage, expected) in [
        (
            json!({"total_input_tokens": 100, "total_output_tokens": 0, "total_tokens": 100, "input_tokens_by_modality": [{"modality": "text", "tokens": 6}]}),
            100,
        ),
        (
            json!({"total_input_tokens": 0, "total_tokens": 100, "input_tokens_by_modality": [{"modality": "text", "tokens": 6}]}),
            0,
        ),
        (json!({"total_input_tokens": 23}), 23),
        (
            json!({"total_tokens": 23, "input_tokens_by_modality": []}),
            23,
        ),
    ] {
        let response = GeminiAdapter::new()
            .translate_system_one_response(json!({
                "answers": {"q": {"type": "noul", "noul": 0.99, "confidence": 0.99}}, "usage": usage
            }))
            .unwrap();
        let usage = response.usage.unwrap();
        assert_eq!(usage.input_tokens, expected);
        assert_eq!(usage.output_tokens, 0);
    }
    let overflow = GeminiAdapter::new().translate_system_one_response(
        json!({"answers": {}, "usage": {"total_input_tokens": 4294967296u64}}),
    );
    assert!(matches!(overflow, Err(CoreError::Parse(_))));
}

#[test]
fn test_prepare_system_one_single_choice_pads_sentinel_and_restores() {
    let adapter = GeminiAdapter::new();
    let mut questions = std::collections::BTreeMap::new();
    questions.insert(
        "which_skill".to_string(),
        openproxy_types::systemone::SystemOneQuestion {
            question_type: openproxy_types::systemone::SystemOneQuestionType::Choice,
            instructions: "Which specialized skill matches?".into(),
            criteria: None,
            options: Some(vec!["destructive-command-gate: Mandatory gate...".into()]),
        },
    );
    let req = openproxy_types::systemone::SystemOneRequest {
        state: serde_json::json!("Current User Query: show me private dns servers"),
        model: None,
        questions,
    };

    let prepared = adapter
        .prepare_system_one_request(&req, "gemini-decision-1")
        .expect("single-option choice should pad sentinel instead of failing validation");
    let payload: Value = serde_json::from_slice(&prepared.body).expect("json");
    let criteria = payload["questions"]["which_skill"]["criteria"]
        .as_object()
        .expect("criteria object");
    assert_eq!(criteria.len(), 2);
    assert!(criteria.contains_key("__none__"));

    let mut resp = adapter
        .translate_system_one_response(json!({
            "answers": {
                "which_skill": {
                    "type": "choice",
                    "choice": "__none__",
                    "confidence": 0.99,
                    "probabilities": {
                        "destructive-command-gate: Mandatory gate...": 0.01,
                        "__none__": 0.99
                    }
                }
            }
        }))
        .expect("translate");
    prepared
        .response_context
        .restore(&mut resp)
        .expect("restore");
    assert_eq!(
        resp.answers["which_skill"].choice.as_deref(),
        Some("__none__")
    );
}
