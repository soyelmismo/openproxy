use super::*;

crate::adapters::native_engine_common::define_ipc_frame_tests!();

#[test]
fn request_rejects_empty_and_excessive_options() {
    let mut request: SystemOneRequest = serde_json::from_value(serde_json::json!({
        "state": "x", "questions": {"q": {"type":"choice", "instructions":"Choose", "options":[]}}
    }))
    .unwrap();
    assert!(validate_request(&request).is_err());
    request.questions.get_mut("q").unwrap().options = Some(vec!["x".into(); 129]);
    assert!(validate_request(&request).is_err());
    request.questions.get_mut("q").unwrap().options = Some(vec!["x".into()]);
    assert!(validate_request(&request).is_ok());
    let question = request.questions["q"].clone();
    request.questions = (0..65).map(|n| (n.to_string(), question.clone())).collect();
    assert!(validate_request(&request).is_err());
}
