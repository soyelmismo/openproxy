use super::resolve_recorded_request_body;
use bytes::Bytes;
use openproxy_types::{OpenAIMessage, OpenAIRequest};

#[test]
fn pii_redaction_fails_closed_when_prepared_messages_missing() {
    let req: OpenAIRequest = serde_json::from_value(serde_json::json!({
        "model": "gpt-4o",
        "messages": [{"role": "user", "content": "my ssn is 123-45-6789"}]
    }))
    .expect("valid OpenAIRequest");
    let raw = Some(Bytes::from_static(
        b"{\"messages\":[{\"content\":\"123-45-6789\"}]}",
    ));

    let recorded = resolve_recorded_request_body(true, raw, &req, None, true, true);
    assert!(
        recorded.is_none(),
        "must fail closed instead of falling back to raw unredacted body"
    );
}

#[test]
fn pii_redaction_uses_prepared_messages_when_present() {
    let req: OpenAIRequest = serde_json::from_value(serde_json::json!({
        "model": "gpt-4o",
        "messages": [{"role": "user", "content": "my ssn is 123-45-6789"}]
    }))
    .expect("valid OpenAIRequest");
    let redacted: Vec<OpenAIMessage> = serde_json::from_value(serde_json::json!([
        {"role": "user", "content": "my ssn is [REDACTED]"}
    ]))
    .expect("valid redacted messages");
    let raw = Some(Bytes::from_static(
        b"{\"messages\":[{\"content\":\"123-45-6789\"}]}",
    ));

    let recorded = resolve_recorded_request_body(true, raw, &req, Some(&redacted), true, true)
        .expect("should record redacted body");
    let text = String::from_utf8(recorded.to_vec()).expect("utf8");
    assert!(text.contains("[REDACTED]"));
    assert!(!text.contains("123-45-6789"));
}
