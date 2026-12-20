use super::*;
use openproxy_types::OpenAIMessage;
use serde_json::Value;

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
fn test_rtk_git_status_compression() {
    let mut msgs = vec![msg(
        "user",
        "On branch main\n  (use \"git add\" to update)\n\tmodified: foo.rs\nnothing added to commit\n",
    )];
    let techniques = apply_rtk(&mut msgs);
    assert!(!techniques.is_empty());
    let result = msgs[0].content.as_ref().and_then(|c| c.as_str()).unwrap();
    assert!(result.contains("On branch main"));
    assert!(result.contains("modified: foo.rs"));
    assert!(!result.contains("use \"git add\""));
}

#[test]
fn test_rtk_empty_content_skipped() {
    let mut msgs = vec![msg("user", "")];
    let techniques = apply_rtk(&mut msgs);
    assert!(techniques.is_empty());
}

#[test]
fn test_rtk_skips_assistant_messages() {
    let mut msgs = vec![msg(
        "assistant",
        "some long text that would normally be filtered",
    )];
    let techniques = apply_rtk(&mut msgs);
    assert!(techniques.is_empty());
}

#[test]
fn test_rtk_preserves_multiline_json_and_error_json() {
    let mut entries = Vec::new();
    for i in 0..140 {
        entries.push(format!("  \"k{i}\": \"value_{i}\""));
    }
    let long_json = format!("{{\n{}\n}}", entries.join(",\n"));
    let error_json =
        "{\n  \"status\": \"error: not found\",\n  \"code\": 404,\n  \"details\": {\"id\": 1}\n}";
    let mut msgs = vec![msg("tool", &long_json), msg("user", error_json)];

    let techniques = apply_rtk(&mut msgs);
    assert!(techniques.is_empty(), "got techniques: {techniques:?}");
    assert_eq!(
        msgs[0].content.as_ref().and_then(|c| c.as_str()).unwrap(),
        long_json
    );
    assert_eq!(
        msgs[1].content.as_ref().and_then(|c| c.as_str()).unwrap(),
        error_json
    );
}

#[test]
fn test_rtk_preserves_content_router_schema_output() {
    let mut rows = vec!["#schema:id,status,msg".to_string()];
    for i in 0..150 {
        let msg_cell = if i == 50 { "error: timeout" } else { "ok" };
        rows.push(format!("{i},done,{msg_cell}"));
    }
    let schema_out = rows.join("\n");
    let mut msgs = vec![msg("tool", &schema_out)];

    let techniques = apply_rtk(&mut msgs);
    assert!(techniques.is_empty(), "got techniques: {techniques:?}");
    assert_eq!(
        msgs[0].content.as_ref().and_then(|c| c.as_str()).unwrap(),
        schema_out
    );
}

#[test]
fn test_rtk_preserves_fenced_code_block_with_error_keyword() {
    let prompt = "I hit error: mismatched types in this snippet:\n```rust\nfn main() {\n    let x: i32 = \"oops\";\n}\n```\nPlease help fix it.";
    let mut msgs = vec![msg("user", prompt)];

    let techniques = apply_rtk(&mut msgs);
    assert!(techniques.is_empty(), "got techniques: {techniques:?}");
    assert_eq!(
        msgs[0].content.as_ref().and_then(|c| c.as_str()).unwrap(),
        prompt
    );
}

#[test]
fn test_rtk_does_not_truncate_long_plain_user_prompt() {
    let long_user_prompt = (0..180)
        .map(|i| format!("Paragraph line {i}: please keep all my instructions intact."))
        .collect::<Vec<_>>()
        .join("\n\n");
    let mut msgs = vec![msg("user", &long_user_prompt)];

    let techniques = apply_rtk(&mut msgs);
    assert!(
        techniques.is_empty(),
        "user plain prompt must not be altered by generic RTK filter: {techniques:?}"
    );
    assert_eq!(
        msgs[0].content.as_ref().and_then(|c| c.as_str()).unwrap(),
        long_user_prompt
    );
}
