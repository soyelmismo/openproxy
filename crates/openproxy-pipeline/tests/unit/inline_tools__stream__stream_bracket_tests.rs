use super::*;
use crate::streaming::{StreamAction, StreamingChunkStage};

fn make_chunk(content: &str) -> String {
    serde_json::json!({
        "choices": [{
            "index": 0,
            "delta": { "content": content },
            "finish_reason": null
        }]
    })
    .to_string()
}

#[test]
fn tool_calls_bracket_marker_split_across_arbitrary_chunks() {
    let full = r#"[TOOL_CALLS][{"name":"calc","arguments":{"nested":{"x":1}}}]"#;
    for chunk_size in [1, 2, 3, 5, 7, 11, 13, 19] {
        let mut extractor = InlineToolStreamExtractor::new();
        let mut emitted_calls = Vec::new();
        let mut offset = 0;
        while offset < full.len() {
            let end = (offset + chunk_size).min(full.len());
            let chunk = make_chunk(&full[offset..end]);
            offset = end;
            if let StreamAction::Mutate(m) = extractor.process_chunk(&chunk) {
                let v: Value = serde_json::from_str(&m).unwrap();
                if let Some(tcs) = v
                    .pointer("/choices/0/delta/tool_calls")
                    .and_then(Value::as_array)
                {
                    emitted_calls.extend(tcs.clone());
                }
            }
        }
        if let Some(res) = extractor.finalize() {
            let v: Value = serde_json::from_str(&res).unwrap();
            if let Some(tcs) = v
                .pointer("/choices/0/delta/tool_calls")
                .and_then(Value::as_array)
            {
                emitted_calls.extend(tcs.clone());
            }
        }
        assert_eq!(emitted_calls.len(), 1, "chunk_size={chunk_size}");
        assert_eq!(emitted_calls[0]["function"]["name"], "calc");
        let args: Value =
            serde_json::from_str(emitted_calls[0]["function"]["arguments"].as_str().unwrap())
                .unwrap();
        assert_eq!(args, serde_json::json!({"nested": {"x": 1}}));
    }
}

#[test]
fn tool_calls_bracket_marker_ignores_escaped_quotes_and_brackets_in_strings() {
    let parts = [
        r#"[TOOL_CALLS][{"name":"echo","arguments":"#,
        r#"{"text":"a]b}c\"}"#,
        r#""}}]"#,
    ];
    let mut extractor = InlineToolStreamExtractor::new();
    let mut emitted = None;
    for part in parts {
        if let StreamAction::Mutate(m) = extractor.process_chunk(&make_chunk(part)) {
            emitted = Some(m);
        }
    }
    let v: Value = serde_json::from_str(&emitted.expect("tool call emitted")).unwrap();
    let tcs = v
        .pointer("/choices/0/delta/tool_calls")
        .unwrap()
        .as_array()
        .unwrap();
    assert_eq!(tcs.len(), 1);
    assert_eq!(tcs[0]["function"]["name"], "echo");
    let args: Value =
        serde_json::from_str(tcs[0]["function"]["arguments"].as_str().unwrap()).unwrap();
    assert_eq!(args["text"], r#"a]b}c"}"#);
}
