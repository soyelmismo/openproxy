use super::fixture::{
    GEMINI_MODEL, assert_gemini_request, gemini_decision_response, public_gemini_combo,
    public_gemini_payload, valid_gemini_answers,
};
use axum::http::StatusCode;
use openproxy_adapters::ProviderAdapterEnum;
use serde_json::{Value, json};

#[test]
fn test_systemone_public_combo_round_trips_gemini_question_and_choice_ids() {
    crate::run_with_big_stack(|| async {
        let harness = public_gemini_combo().await;
        let id = "nightly-database-failure-requires-manual-failover-".repeat(4);
        let description = "Database is down and requires manual failover";
        let mut payload = public_gemini_payload();
        let question_id = "urgency / prioridad";
        let mut question = payload["questions"]
            .as_object_mut()
            .unwrap()
            .remove("urgency")
            .unwrap();
        question["criteria"] = json!({(&id): description, "normal": "No intervention needed"});
        payload["questions"][question_id] = question;
        let request = serde_json::from_value(payload.clone()).expect("System One request");
        let adapter = ProviderAdapterEnum::from_provider_id("gemini").expect("Gemini adapter");
        let prepared = adapter
            .prepare_system_one_request(&request, GEMINI_MODEL)
            .expect("prepare request");
        let wire: Value = serde_json::from_slice(&prepared.body).expect("Gemini wire request");
        let (question_alias, wire_question) = wire["questions"]
            .as_object()
            .unwrap()
            .iter()
            .find(|(_, q)| q["type"] == "choice")
            .unwrap();
        assert_ne!(question_alias, question_id);
        let wire_criteria = wire_question["criteria"]
            .as_object()
            .expect("criteria object");
        let (alias, _) = wire_criteria
            .iter()
            .find(|(_, value)| value.as_str() == Some(description))
            .expect("alias for long ID");
        assert_ne!(alias, &id);
        assert!(alias.is_ascii() && alias.len() <= 128);
        assert_eq!(wire_criteria["normal"], "No intervention needed");

        let mut answers = valid_gemini_answers();
        answers.as_object_mut().unwrap().remove("urgency");
        answers[question_alias] = json!({
            "type": "choice", "choice": alias, "confidence": 0.9,
            "probabilities": {(alias): 0.9, "normal": 0.1}
        });
        harness
            .mock_handle
            .set_decisions_response(gemini_decision_response(answers));
        let (status, response) = harness.client_systemone_call(payload).await;
        assert_eq!(status, StatusCode::OK, "Gemini combo response: {response}");
        assert_eq!(
            response["answers"][question_id],
            json!({
                "type": "choice", "choice": id, "confidence": 0.9,
                "probabilities": {(&id): 0.9, "normal": 0.1}
            })
        );
        let requests = harness.mock_handle.recorded_requests();
        let [gemini] = requests.as_slice() else {
            panic!("only Gemini may be called: {requests:?}");
        };
        assert_gemini_request(gemini);
        assert_eq!(
            gemini.body["questions"][question_alias]["criteria"],
            json!(wire_criteria)
        );
    });
}

#[test]
fn test_systemone_gemini_incompatible_rubric_falls_back_without_upstream_call() {
    crate::run_with_big_stack(|| async {
        let harness = public_gemini_combo().await;
        let mut payload = public_gemini_payload();
        // Valid native SystemOne shorthand, but Gemini score criteria require at least two options.
        payload["questions"]["impact"]["options"] = json!(["low"]);
        let (status, response) = harness.client_systemone_call(payload).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "native fallback response: {response}"
        );
        let requests = harness.mock_handle.recorded_requests();
        let [fallback] = requests.as_slice() else {
            panic!("only the native fallback may be called: {requests:?}");
        };
        assert_eq!(fallback.path, "/v1/systemone");
    });
}
