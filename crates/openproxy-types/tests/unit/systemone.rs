use super::*;

use serde_json::json;

#[test]
fn options_supply_criteria_without_overriding_explicit_criteria() {
    let req: SystemOneRequest = serde_json::from_value(json!({
        "state": "state",
        "questions": {
            "choice": {"options": ["a", "b"]},
            "score": {"type": "score", "options": ["low", "high"]},
            "noul": {"type": "noul", "options": ["yes", "no"]},
            "explicit": {"options": ["ignored"], "criteria": {"a": "definition"}}
        }
    }))
    .unwrap();
    assert_eq!(
        req.questions["choice"].effective_criteria().as_deref(),
        Some(&json!({"a": "a", "b": "b"}))
    );
    assert_eq!(
        req.questions["score"].effective_criteria().as_deref(),
        Some(&json!(["low", "high"]))
    );
    assert!(req.questions["noul"].effective_criteria().is_none());
    assert_eq!(
        req.questions["explicit"].effective_criteria().as_deref(),
        Some(&json!({"a": "definition"}))
    );
}

#[test]
fn response_requires_all_requested_typed_values() {
    let req: SystemOneRequest = serde_json::from_value(json!({
        "state": "state", "questions": {"a": {}, "b": {"type": "score"}, "c": {"type": "noul"}}
    }))
    .unwrap();
    let mut response: SystemOneResponse = serde_json::from_value(json!({"answers": {
        "a": {"choice": "ok"}, "b": {"type": "score", "score": 0}, "c": {"type": "noul", "noul": 0}
    }}))
    .unwrap();
    assert!(response.validate_answers(&req).is_ok());
    let mut answer = response.answers.remove("c").unwrap();
    assert!(
        response
            .validate_answers(&req)
            .unwrap_err()
            .to_string()
            .contains("missing answer")
    );
    answer.noul = None;
    response.answers.insert("c".into(), answer);
    assert!(response.validate_answers(&req).is_err());
    let answer = response.answers.get_mut("c").unwrap();
    answer.noul = Some(0.0);
    answer.question_type = SystemOneQuestionType::Choice;
    assert!(response.validate_answers(&req).is_err());
}

#[test]
fn test_systemone_usage_total() {
    let usage_fallback = SystemOneUsage {
        input_tokens: 100,
        output_tokens: 50,
        total_tokens: None,
    };
    assert_eq!(usage_fallback.total(), 150);

    let usage_explicit = SystemOneUsage {
        input_tokens: 100,
        output_tokens: 50,
        total_tokens: Some(200),
    };
    assert_eq!(usage_explicit.total(), 200);
}

#[test]
fn test_systemone_question_type_serde() {
    assert_eq!(
        serde_json::to_string(&SystemOneQuestionType::Choice).expect("serialize"),
        "\"choice\""
    );
    assert_eq!(
        serde_json::to_string(&SystemOneQuestionType::Score).expect("serialize"),
        "\"score\""
    );
    assert_eq!(
        serde_json::to_string(&SystemOneQuestionType::Noul).expect("serialize"),
        "\"noul\""
    );

    let q_type: SystemOneQuestionType = serde_json::from_str("\"choice\"").expect("deserialize");
    assert_eq!(q_type, SystemOneQuestionType::Choice);
}
