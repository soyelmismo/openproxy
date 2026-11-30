use super::*;
use serde_json::json;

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
fn test_smart_crusher_lossless_csv_schema() {
    let mut items = Vec::new();
    for i in 1..=10 {
        items.push(json!({
            "id": i,
            "name": format!("user{}", i),
            "status": "ok"
        }));
    }
    let content = serde_json::to_string(&Value::Array(items)).unwrap();
    let mut msgs = vec![msg("tool", &content)];
    let applied = smart_crush_tool_results(&mut msgs);
    assert_eq!(applied, vec![LOSSLESS_TECHNIQUE]);
    let out = msgs[0].content.as_ref().and_then(|c| c.as_str()).unwrap();
    // Keys serialize alphabetically (BTreeMap default): id, name, status.
    assert!(out.starts_with("#schema:id,name,status"), "got: {out}");
    assert!(out.contains("user1"));
    assert!(out.contains("user10"));
    // No JSON braces should remain in a CSV rendering.
    assert!(!out.contains('{'));
    assert!(!out.contains('}'));
}

#[test]
fn test_smart_crusher_lossy_keeps_errors() {
    let mut items = Vec::new();
    for i in 0..20 {
        let status = if i == 2 || i == 10 || i == 19 {
            "error"
        } else {
            "ok"
        };
        // Each item gets a unique field name so the union of field names
        // (21 of them) is huge compared to per-item field count (2).
        // That makes the ≥80% coverage check fail and we land on the
        // lossy path.
        let mut obj = serde_json::Map::new();
        obj.insert(format!("k{i}"), Value::String("v".to_string()));
        obj.insert("status".to_string(), Value::String(status.to_string()));
        items.push(Value::Object(obj));
    }
    let content = serde_json::to_string(&Value::Array(items)).unwrap();
    let mut msgs = vec![msg("tool", &content)];
    let applied = smart_crush_tool_results(&mut msgs);
    assert_eq!(applied, vec![LOSSY_TECHNIQUE]);
    let out = msgs[0].content.as_ref().and_then(|c| c.as_str()).unwrap();
    assert!(out.starts_with("[#crushed:"), "got: {out}");
    // All three error items must be retained, regardless of position
    // (one is in the head, one in the middle, one in the tail).
    let error_count = out.matches("error").count();
    assert_eq!(error_count, 3, "expected 3 error items kept, got: {out}");
}

#[test]
fn test_smart_crusher_skips_small_arrays() {
    let items = vec![
        json!({"id": 1, "name": "a"}),
        json!({"id": 2, "name": "b"}),
        json!({"id": 3, "name": "c"}),
    ];
    let content = serde_json::to_string(&Value::Array(items)).unwrap();
    let original = &content;
    let mut msgs = vec![msg("tool", &content)];
    let applied = smart_crush_tool_results(&mut msgs);
    assert!(applied.is_empty());
    assert_eq!(
        msgs[0].content.as_ref().and_then(|c| c.as_str()).unwrap(),
        original
    );
}

#[test]
fn test_smart_crusher_skips_non_json() {
    let original = "just some plain text, not json at all";
    let mut msgs = vec![msg("tool", original)];
    let applied = smart_crush_tool_results(&mut msgs);
    assert!(applied.is_empty());
    assert_eq!(
        msgs[0].content.as_ref().and_then(|c| c.as_str()).unwrap(),
        original
    );
}

#[test]
fn test_smart_crusher_skips_non_array_json() {
    let original = r#"{"key":"value"}"#;
    let mut msgs = vec![msg("tool", original)];
    let applied = smart_crush_tool_results(&mut msgs);
    assert!(applied.is_empty());
    assert_eq!(
        msgs[0].content.as_ref().and_then(|c| c.as_str()).unwrap(),
        original
    );
}

#[test]
fn test_smart_crusher_dedups_identical() {
    let mut items = Vec::new();
    for _ in 0..5 {
        items.push(json!({"a": "x"}));
    }
    for _ in 0..5 {
        items.push(json!({"b": "y"}));
    }
    let content = serde_json::to_string(&Value::Array(items)).unwrap();
    let mut msgs = vec![msg("tool", &content)];
    let applied = smart_crush_tool_results(&mut msgs);
    assert_eq!(applied, vec![LOSSY_TECHNIQUE]);
    let out = msgs[0].content.as_ref().and_then(|c| c.as_str()).unwrap();
    // Coverage fails (each item has 1 of 2 fields), so we land on lossy.
    // Selection: first 3 = {a:x},{a:x},{a:x} (dedup → 1), last 2 =
    // {b:y},{b:y} (dedup → 1). Total kept = 2, dropped = 8.
    assert!(out.contains("[{\"a\":\"x\"},{\"b\":\"y\"}]"), "got: {out}");
    assert!(out.contains("\"_dropped\":8"), "got: {out}");
}

#[test]
fn test_smart_crusher_never_produces_larger_output() {
    // 5 items with totally disjoint keys: the union of field names is 5,
    // each item has 1 field, so ≥80% coverage fails and lossless is
    // skipped. Lossy would emit a 29-byte header + JSON + dropped
    // summary that exceeds the 50-byte input, so it must be skipped too
    // — message untouched, no technique reported.
    let items = vec![
        json!({"a": "b"}),
        json!({"c": "d"}),
        json!({"e": "f"}),
        json!({"g": "h"}),
        json!({"i": "j"}),
    ];
    let content = serde_json::to_string(&Value::Array(items)).unwrap();
    let original = &content;
    let mut msgs = vec![msg("tool", &content)];
    let applied = smart_crush_tool_results(&mut msgs);
    assert!(
        applied.is_empty(),
        "expected no technique, got: {applied:?}"
    );
    assert_eq!(
        msgs[0].content.as_ref().and_then(|c| c.as_str()).unwrap(),
        original
    );
}
