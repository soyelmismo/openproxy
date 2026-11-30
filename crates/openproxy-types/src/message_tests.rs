use super::*;
use serde_json::json;

#[test]
fn test_map_stop_reason_to_finish_reason() {
    const CONST_CHECK: &str = map_stop_reason_to_finish_reason("tool_use");
    assert_eq!(CONST_CHECK, "tool_calls");

    for reason in ["end_turn", "stop", "stop_sequence", "end", "complete", ""] {
        assert_eq!(map_stop_reason_to_finish_reason(reason), "stop");
    }
    for reason in ["max_tokens", "length"] {
        assert_eq!(map_stop_reason_to_finish_reason(reason), "length");
    }
    for reason in [
        "tool_use",
        "tool_call",
        "tool_calls",
        "toolUse",
        "toolCall",
        "toolCalls",
    ] {
        assert_eq!(map_stop_reason_to_finish_reason(reason), "tool_calls");
    }
    for reason in ["content_filter", "safety"] {
        assert_eq!(map_stop_reason_to_finish_reason(reason), "content_filter");
    }
    assert_eq!(
        map_stop_reason_to_finish_reason("unexpected_reason"),
        "stop"
    );
}

#[test]
fn test_extract_text_plain_string() {
    let msg = OpenAIMessage {
        role: "user".to_string(),
        content: Some(json!("hello world")),
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extra: serde_json::Map::default(),
    };
    assert_eq!(msg.extract_text(), "hello world");
    assert_eq!(msg.extract_text_lossless(), Some("hello world"));
}

#[test]
fn test_extract_text_array_parts() {
    let msg = OpenAIMessage {
        role: "user".to_string(),
        content: Some(json!([
            {"type": "text", "text": "hello "},
            {"type": "text", "text": "world"}
        ])),
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extra: serde_json::Map::default(),
    };
    assert_eq!(msg.extract_text(), "hello world");
    assert_eq!(msg.extract_text_lossless(), None);
}

#[test]
fn test_extract_text_array_with_content_field() {
    let msg = OpenAIMessage {
        role: "user".to_string(),
        content: Some(json!([
            {"type": "text", "content": "foo "},
            {"type": "text", "content": "bar"}
        ])),
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extra: serde_json::Map::default(),
    };
    assert_eq!(msg.extract_text(), "foo bar");
    assert_eq!(msg.extract_text_lossless(), None);
}

#[test]
fn test_extract_text_array_plain_strings() {
    let msg = OpenAIMessage {
        role: "user".to_string(),
        content: Some(json!(["hello ", "world"])),
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extra: serde_json::Map::default(),
    };
    assert_eq!(msg.extract_text(), "hello world");
    assert_eq!(msg.extract_text_lossless(), None);
}

#[test]
fn test_extract_text_array_mixed() {
    let msg = OpenAIMessage {
        role: "user".to_string(),
        content: Some(json!([
            "first ",
            {"type": "text", "text": "second "},
            {"type": "text", "content": "third"}
        ])),
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extra: serde_json::Map::default(),
    };
    assert_eq!(msg.extract_text(), "first second third");
    assert_eq!(msg.extract_text_lossless(), None);
}

#[test]
fn test_extract_text_none_and_null() {
    let msg_none = OpenAIMessage {
        role: "assistant".to_string(),
        content: None,
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extra: serde_json::Map::default(),
    };
    assert_eq!(msg_none.extract_text(), "");
    assert_eq!(msg_none.extract_text_lossless(), None);

    let msg_null = OpenAIMessage {
        role: "assistant".to_string(),
        content: Some(json!(null)),
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extra: serde_json::Map::default(),
    };
    assert_eq!(msg_null.extract_text(), "");
    assert_eq!(msg_null.extract_text_lossless(), None);
}

#[test]
fn test_extract_content_part_text() {
    assert_eq!(extract_content_part_text(&json!({"text": "abc"})), "abc");
    assert_eq!(extract_content_part_text(&json!({"content": "xyz"})), "xyz");
    assert_eq!(
        extract_content_part_text(&json!({"type": "thinking", "thinking": "step1"})),
        "step1"
    );
    assert_eq!(
        extract_content_part_text(&json!({"type": "reasoning", "reasoning": "step2"})),
        "step2"
    );
    assert_eq!(extract_content_part_text(&json!("str")), "str");
    assert_eq!(extract_content_part_text(&json!(null)), "");
    assert_eq!(extract_content_part_text(&json!(123)), "123");
}

#[test]
fn test_target_format_as_str_and_parse() {
    for fmt in [
        TargetFormat::Openai,
        TargetFormat::Anthropic,
        TargetFormat::Gemini,
        TargetFormat::Responses,
        TargetFormat::Atomesus,
        TargetFormat::CommandCodeGo,
    ] {
        assert_eq!(TargetFormat::parse(fmt.as_str()).unwrap(), fmt);
    }
    assert!(TargetFormat::parse("unknown").is_err());
}

#[test]
fn test_sanitize_message_name() {
    // Tool messages always drop name
    assert_eq!(sanitize_message_name("tool", Some("get_weather")), None);
    assert_eq!(sanitize_message_name("tool", Some("")), None);

    // Empty / whitespace
    assert_eq!(sanitize_message_name("user", Some("")), None);
    assert_eq!(sanitize_message_name("user", Some("   ")), None);
    assert_eq!(sanitize_message_name("user", None), None);

    // Disallowed chars become underscores
    assert_eq!(
        sanitize_message_name("user", Some("John Doe")),
        Some("John_Doe".into())
    );
    assert_eq!(
        sanitize_message_name("assistant", Some("tool.call:1")),
        Some("tool_call_1".into())
    );
    assert_eq!(
        sanitize_message_name("system", Some("agent@domain/1")),
        Some("agent_domain_1".into())
    );

    // Only invalid characters
    assert_eq!(sanitize_message_name("user", Some("???")), None);

    // Preserves valid characters and length truncation
    assert_eq!(
        sanitize_message_name("user", Some("valid-name_123")),
        Some("valid-name_123".into())
    );
    let long = "a".repeat(100);
    let sanitized = sanitize_message_name("user", Some(&long)).unwrap();
    assert_eq!(sanitized.len(), 64);
}

#[test]
fn test_deserialize_and_sanitize_name() {
    let json_empty = json!({
        "role": "user",
        "content": "hello",
        "name": ""
    });
    let msg: OpenAIMessage = serde_json::from_value(json_empty).unwrap();
    assert_eq!(msg.name, None);

    let json_tool = json!({
        "role": "tool",
        "content": "result",
        "name": "calc",
        "tool_call_id": "call_123"
    });
    let mut msg_tool: OpenAIMessage = serde_json::from_value(json_tool).unwrap();
    msg_tool.sanitize_name();
    assert_eq!(msg_tool.name, None);

    let json_spaces = json!({
        "role": "assistant",
        "content": "ok",
        "name": "My Agent"
    });
    let mut msg_spaces: OpenAIMessage = serde_json::from_value(json_spaces).unwrap();
    msg_spaces.sanitize_name();
    assert_eq!(msg_spaces.name, Some("My_Agent".into()));
}

#[cfg(test)]
mod stop_tests {
    use super::*;

    #[test]
    fn test_openai_request_stop_string_array_null() {
        let req_str: OpenAIRequest =
            serde_json::from_str(r#"{"model":"gpt-4","stop":"END"}"#).unwrap();
        assert_eq!(req_str.stop, Some(vec!["END".to_string()]));

        let req_arr: OpenAIRequest =
            serde_json::from_str(r#"{"model":"gpt-4","stop":["END","STOP"]}"#).unwrap();
        assert_eq!(
            req_arr.stop,
            Some(vec!["END".to_string(), "STOP".to_string()])
        );

        let req_null: OpenAIRequest =
            serde_json::from_str(r#"{"model":"gpt-4","stop":null}"#).unwrap();
        assert_eq!(req_null.stop, None);
    }
}

#[test]
fn test_is_media_content_part_all_variants_and_text_extraction_contract() {
    let media_types = [
        "image_url",
        "input_image",
        "image",
        "input_audio",
        "audio",
        "input_video",
        "video_url",
        "video",
        "file",
        "input_file",
        "document",
    ];
    for ty in media_types {
        let part = json!({ "type": ty, "data": "base64payload..." });
        assert!(
            is_media_content_part(&part),
            "expected type '{ty}' to be recognized as media"
        );
        assert_eq!(
            extract_content_part_text(&part),
            "",
            "media part '{ty}' must extract as empty string so base64 does not inflate tokens"
        );
    }

    // Typeless key-presence fallback
    for key in ["image_url", "video_url", "input_audio", "file"] {
        let part = json!({ key: { "url": "data:application/octet-stream;base64,AAAA" } });
        assert!(
            is_media_content_part(&part),
            "expected typeless object with key '{key}' to be recognized as media"
        );
        assert_eq!(extract_content_part_text(&part), "");
    }

    // Negative cases: plain text, unknown object, JSON primitives
    let text_part = json!({ "type": "text", "text": "hello world" });
    assert!(!is_media_content_part(&text_part));
    assert_eq!(extract_content_part_text(&text_part), "hello world");

    let unknown_obj = json!({ "type": "custom_widget", "foo": "bar" });
    assert!(!is_media_content_part(&unknown_obj));
    assert!(!is_media_content_part(&json!("raw string")));
    assert!(!is_media_content_part(&json!(42)));
    assert!(!is_media_content_part(&json!(null)));
    assert!(!is_media_content_part(&json!([])));
}
