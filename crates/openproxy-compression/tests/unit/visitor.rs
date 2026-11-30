use super::*;
use serde_json::json;

#[test]
fn test_mutate_plain_string_content() {
    let mut msg = OpenAIMessage {
        role: "user".to_string(),
        content: Some(Value::String("hello   world".to_string())),
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extra: serde_json::Map::default(),
    };

    let changed = mutate_message_text(&mut msg, |text| Some(text.replace("   ", " ")));
    assert!(changed);
    assert_eq!(msg.content, Some(Value::String("hello world".to_string())));
}

#[test]
fn test_mutate_array_parts_content() {
    let mut msg = OpenAIMessage {
        role: "user".to_string(),
        content: Some(json!([
            {"type": "text", "text": "foo   bar"},
            {"type": "image_url", "image_url": {"url": "https://example.com/img.png"}},
            {"type": "text", "text": "baz   qux"}
        ])),
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extra: serde_json::Map::default(),
    };

    let changed = mutate_message_text(&mut msg, |text| Some(text.replace("   ", " ")));
    assert!(changed);

    let parts = msg.content.as_ref().unwrap().as_array().unwrap();
    assert_eq!(parts[0]["text"], "foo bar");
    assert_eq!(parts[1]["type"], "image_url");
    assert_eq!(parts[2]["text"], "baz qux");
}

#[test]
fn test_no_mutation_when_unchanged() {
    let mut msg = OpenAIMessage {
        role: "user".to_string(),
        content: Some(Value::String("already clean".to_string())),
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extra: serde_json::Map::default(),
    };

    let changed = mutate_message_text(&mut msg, |_| None);
    assert!(!changed);
    assert_eq!(
        msg.content,
        Some(Value::String("already clean".to_string()))
    );
}
