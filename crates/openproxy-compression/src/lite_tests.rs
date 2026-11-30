use super::*;
use serde_json::{Value, json};

fn msg(role: &str, content: &str) -> OpenAIMessage {
    OpenAIMessage {
        role: role.to_string(),
        content: Some(Value::String(content.to_string())),
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extra: serde_json::Map::default(),
    }
}

#[test]
fn test_collapse_whitespace_triple_newline() {
    let mut msgs = vec![msg("user", "hello\n\n\nworld")];
    let applied = collapse_whitespace(&mut msgs);
    assert!(!applied.is_empty());
    assert_eq!(
        msgs[0].content.as_ref().and_then(|c| c.as_str()).unwrap(),
        "hello\n\nworld"
    );
}

#[test]
fn test_dedup_system_prompt_removes_duplicate() {
    let mut msgs = vec![
        msg("system", "You are a helpful assistant."),
        msg("system", "You are a helpful assistant."),
        msg("user", "hello"),
    ];
    let applied = dedup_system_prompt(&mut msgs);
    assert!(!applied.is_empty());
    assert_eq!(msgs.len(), 2);
}

fn tool_msg(content: impl Into<String>, call_id: Option<&str>) -> OpenAIMessage {
    OpenAIMessage {
        role: "tool".into(),
        content: Some(Value::String(content.into())),
        name: None,
        tool_call_id: call_id.map(Into::into),
        tool_calls: None,
        extra: serde_json::Map::default(),
    }
}

#[test]
fn test_compress_tool_results_truncates() {
    let mut msgs = vec![tool_msg("x".repeat(3000), Some("call_1"))];
    let applied = compress_tool_results(&mut msgs);
    assert!(!applied.is_empty());
    let result = msgs[0].content.as_ref().and_then(|c| c.as_str()).unwrap();
    assert!(result.len() < 2500 && result.contains("[truncated"));
}

#[test]
fn compress_tool_results_handles_multibyte_utf8_at_boundary() {
    let emoji = "😀";
    let mut content = String::from("a");
    for _ in 0..2000 {
        content.push_str(emoji);
    }
    content.push_str(" trailing text");
    assert!(content.chars().count() > MAX_TOOL_CHARS);

    let mut msgs = vec![tool_msg(content, None)];
    let applied = compress_tool_results(&mut msgs);
    assert!(applied.contains(&"lite::compress_tool_results"));
    if let Some(Value::String(s)) = &msgs[0].content {
        assert!(s.contains("…[truncated 15 chars]"));
    } else {
        panic!("content should still be a string after truncation");
    }
}

#[test]
fn compress_tool_results_does_not_truncate_multibyte_under_max_chars() {
    let emoji = "😀";
    let mut content = String::new();
    for _ in 0..600 {
        content.push_str(emoji);
    }
    let mut msgs = vec![tool_msg(content.clone(), None)];
    assert!(compress_tool_results(&mut msgs).is_empty());
    assert_eq!(msgs[0].content.as_ref().unwrap().as_str().unwrap(), content);
}

#[test]
fn test_remove_redundant_content_removes_same() {
    let mut msgs = vec![
        msg("assistant", "Hello!"),
        msg("assistant", "Hello!"),
        msg("user", "Hi"),
    ];
    assert!(!remove_redundant_content(&mut msgs).is_empty());
    assert_eq!(msgs.len(), 2);
}

#[test]
fn test_replace_image_urls_replaces_data_uri() {
    let mut msgs = vec![OpenAIMessage {
        role: "user".into(),
        content: Some(
            json!([{"type": "image_url", "image_url": {"url": "data:image/png;base64,iVBOR..."}}]),
        ),
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extra: serde_json::Map::default(),
    }];
    assert!(!replace_image_urls(&mut msgs).is_empty());
    let parts = msgs[0].content.as_ref().and_then(|c| c.as_array()).unwrap();
    assert!(parts[0]["text"].as_str().unwrap().contains("[image: png]"));
}

#[test]
fn test_apply_lite_all_techniques() {
    let mut msgs = vec![
        msg("system", "sys"),
        msg("system", "sys"),
        msg("user", "a\n\n\nb"),
        tool_msg("x".repeat(3000), Some("c1")),
    ];
    let techniques = apply_lite(&mut msgs);
    assert!(!techniques.is_empty());
    assert_eq!(msgs.len(), 3);
    let tool_content = msgs[2].content.as_ref().and_then(|c| c.as_str()).unwrap();
    assert_eq!(
        tool_content.len(),
        3000,
        "apply_lite must not truncate tool output"
    );
}

#[test]
fn test_normalize_whitespace_cases() {
    const CASES: &[(&str, &str)] = &[
        ("line1\n\n\n\n\nline2", "line1\n\nline2"),
        ("para1\n\npara2", "para1\n\npara2"),
        ("line1   \nline2\t\nline3", "line1\nline2\nline3"),
        ("line1\nline2   ", "line1\nline2"),
        ("line1\nline2\n\npara2", "line1\nline2\n\npara2"),
        ("hello 世界   \nnext line", "hello 世界\nnext line"),
        ("😀😀😀\n\n\n😀😀", "😀😀😀\n\n😀😀"),
    ];
    for (input, expected) in CASES {
        assert_eq!(
            normalize_message_whitespace(input),
            *expected,
            "failed for input: {input:?}"
        );
    }
}

#[test]
fn test_clean_invisible_unicode() {
    let mut msgs = vec![msg(
        "user",
        "Hello\u{FEFF}\u{200B} world!\r\nSecond line.\0",
    )];
    let applied = clean_invisible_unicode(&mut msgs);
    assert!(!applied.is_empty());
    assert_eq!(
        msgs[0].content.as_ref().and_then(|c| c.as_str()).unwrap(),
        "Hello world!\nSecond line."
    );
}

#[test]
fn test_strip_ansi_escapes() {
    let mut msgs = vec![msg(
        "tool",
        "\x1b[32mSuccess\x1b[0m: built target \x1b[1;34mfoo\x1b[0m",
    )];
    let applied = strip_ansi_escapes(&mut msgs);
    assert!(!applied.is_empty());
    assert_eq!(
        msgs[0].content.as_ref().and_then(|c| c.as_str()).unwrap(),
        "Success: built target foo"
    );
}

#[test]
fn test_compact_json() {
    let pretty =
        "{\n  \"name\": \"test\",\n  \"count\": 42,\n  \"nested\": {\n    \"ok\": true\n  }\n}";
    let mut msgs = vec![msg("tool", pretty)];
    let applied = compact_json(&mut msgs);
    assert!(!applied.is_empty());
    let res = msgs[0].content.as_ref().and_then(|c| c.as_str()).unwrap();
    assert_eq!(
        res,
        "{\"name\":\"test\",\"count\":42,\"nested\":{\"ok\":true}}"
    );
}

#[test]
fn test_collapse_ascii_separators() {
    let mut msgs = vec![msg(
        "user",
        "Start\n------------------------------------------------------------\nEnd",
    )];
    let applied = collapse_ascii_separators(&mut msgs);
    assert!(!applied.is_empty());
    assert_eq!(
        msgs[0].content.as_ref().and_then(|c| c.as_str()).unwrap(),
        "Start\n----------\nEnd"
    );
}

#[test]
fn test_apply_lite_preserves_separators_in_json() {
    let compact = r#"{"sep1":"================"}"#;
    let pretty = "{\n  \"sep2\": \"================\"\n}";
    let expected_pretty = r#"{"sep2":"================"}"#;
    let mut msgs = vec![msg("tool", compact), msg("tool", pretty)];
    let _ = apply_lite(&mut msgs);
    assert_eq!(
        msgs[0].content.as_ref().and_then(|c| c.as_str()).unwrap(),
        compact
    );
    assert_eq!(
        msgs[1].content.as_ref().and_then(|c| c.as_str()).unwrap(),
        expected_pretty
    );
}

#[test]
fn test_apply_lite_preserves_separators_in_fenced_code_blocks() {
    let content = "Before\n--------------------\n```rust\nlet s = \"----------------\";\n```\n~~~text\n====================\n~~~\nAfter\n====================";
    let expected = "Before\n----------\n```rust\nlet s = \"----------------\";\n```\n~~~text\n====================\n~~~\nAfter\n==========";
    let mut msgs = vec![msg("user", content)];
    let applied = apply_lite(&mut msgs);
    assert!(applied.contains(&"lite::collapse_separators"));
    assert_eq!(
        msgs[0].content.as_ref().and_then(|c| c.as_str()).unwrap(),
        expected
    );
}
