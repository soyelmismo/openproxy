use super::*;

#[test]
fn test_parse_sse_data_line_variants() {
    assert_eq!(parse_sse_data_line(""), None);
    assert_eq!(parse_sse_data_line("\r\n"), None);
    assert_eq!(parse_sse_data_line(": keep-alive"), None);
    assert_eq!(parse_sse_data_line("event: message"), None);
    assert_eq!(parse_sse_data_line("data:"), None);
    assert_eq!(parse_sse_data_line("data:   \r\n"), None);
    assert_eq!(parse_sse_data_line("data: [DONE]"), Some("[DONE]"));
    assert_eq!(parse_sse_data_line("data:[DONE]\r\n"), Some("[DONE]"));
    assert_eq!(parse_sse_data_line("data: {\"a\":1}\n"), Some("{\"a\":1}"));
    assert_eq!(
        parse_sse_data_line("data:   hello world  \r\n"),
        Some("hello world  ")
    );
}

#[test]
fn format_sse_line_produces_correct_output() {
    let v = serde_json::json!({"test": true});
    let line = format_sse_line(&v);
    assert_eq!(line, "data: {\"test\":true}\n\n");
}

#[test]
fn format_sse_line_with_null() {
    let line = format_sse_line(&Value::Null);
    assert_eq!(line, "data: null\n\n");
}

#[test]
fn format_sse_line_with_empty_object() {
    let line = format_sse_line(&serde_json::json!({}));
    assert_eq!(line, "data: {}\n\n");
}

#[test]
fn append_sse_event_produces_correct_output() {
    let mut buf = bytes::BytesMut::new();
    append_sse_event(&mut buf, "test_event", &serde_json::json!({"foo": "bar"}));
    assert_eq!(
        std::str::from_utf8(&buf).unwrap(),
        "event: test_event\ndata: {\"foo\":\"bar\"}\n\n"
    );
}

#[test]
fn sse_done_constant_value() {
    assert_eq!(
        std::str::from_utf8(crate::pipeline::SSE_DONE_BYTES.as_ref()).unwrap(),
        "data: [DONE]\n\n"
    );
}

#[test]
fn parse_sse_data_line_edge_cases() {
    assert_eq!(parse_sse_data_line(""), None);
    assert_eq!(parse_sse_data_line("data: "), None);

    let utf8_line = "data: {\"content\": \"こんにちは\"}";
    assert_eq!(
        parse_sse_data_line(utf8_line),
        Some("{\"content\": \"こんにちは\"}")
    );

    let malformed_line = "data: {\"content\": \"malformed";
    assert_eq!(
        parse_sse_data_line(malformed_line),
        Some("{\"content\": \"malformed")
    );

    let multi_colon = "data: :data:hello";
    assert_eq!(parse_sse_data_line(multi_colon), Some(":data:hello"));
}

#[test]
fn test_parse_inline_sse_error_string_code() {
    let payload = r#"{"error": {"message": "I'm sorry, but I can't share details of my architecture or training process. Would you like to learn about how language models work in general instead?", "type": "content_filter_error", "param": null, "code": "content_filter"}}"#;
    let err = parse_inline_sse_error(payload).expect("should parse content_filter error");
    assert_eq!(err.status_code, 400);
    assert!(err.message.starts_with("I'm sorry"));
}

#[test]
fn test_parse_inline_sse_error_numeric_code() {
    let payload = r#"{"error": {"message": "Rate limit exceeded", "code": 429}}"#;
    let err = parse_inline_sse_error(payload).expect("should parse rate limit");
    assert_eq!(err.status_code, 429);
    assert_eq!(err.message, "Rate limit exceeded");
}

#[test]
fn test_parse_inline_sse_error_string_payload() {
    let payload = r#"{"error": "Internal upstream failure"}"#;
    let err = parse_inline_sse_error(payload).expect("should parse string error");
    assert_eq!(err.status_code, 502);
    assert_eq!(err.message, "Internal upstream failure");
}

#[test]
fn test_parse_inline_sse_error_ignores_choices() {
    let payload = r#"{"choices": [{"delta": {"content": "Hello"}}], "error": null}"#;
    assert!(parse_inline_sse_error(payload).is_none());
}

#[test]
fn test_sse_payload_needs_parse_whitespace_tolerance() {
    assert!(!sse_payload_needs_parse(
        r#"{"choices":[{"delta":{"content":"a"},"finish_reason":null}]}"#
    ));
    assert!(!sse_payload_needs_parse(
        r#"{"choices":[{"delta":{"content":"a"},"finish_reason": null}]}"#
    ));
    assert!(!sse_payload_needs_parse(
        r#"{"choices":[{"delta":{"content":"a"},"finish_reason" :  null}]}"#
    ));

    assert!(sse_payload_needs_parse(
        r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#
    ));
    assert!(sse_payload_needs_parse(
        r#"{"choices":[{"delta":{},"finish_reason": "stop"}]}"#
    ));
    assert!(sse_payload_needs_parse(
        r#"{"choices":[{"delta":{},"finish_reason" : "length"}]}"#
    ));

    assert!(sse_payload_needs_parse(
        r#"{"choices":[],"usage":{"prompt_tokens":10}}"#
    ));
    assert!(sse_payload_needs_parse(
        r#"{"choices":[],"usage": {"prompt_tokens":10}}"#
    ));
    assert!(sse_payload_needs_parse(
        r#"{"choices":[],"usage" :  {"prompt_tokens":10}}"#
    ));
}

#[test]
fn test_sse_payload_needs_parse_multi_occurrence_fields() {
    let multi_finish = r#"{"choices":[{"index":0,"delta":{},"finish_reason":null},{"index":1,"delta":{},"finish_reason":"stop"}]}"#;
    assert!(sse_payload_needs_parse(multi_finish));

    let multi_usage = r#"{"choices":[],"usage":null,"extra":{"usage":{"prompt_tokens":5}}}"#;
    assert!(sse_payload_needs_parse(multi_usage));
}
