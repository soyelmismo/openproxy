use super::*;
use openproxy_types::error::CoreError;

#[test]
fn parse_openai_data_line() {
    let line = r#"data: {"id":"chatcmpl-1","object":"chat.completion.chunk","created":0,"model":"gpt-4","choices":[{"index":0,"delta":{"content":"Hi"},"finish_reason":null}]}"#;
    let chunk = parse_openai_sse_line(line).unwrap().unwrap();
    assert!(!chunk.done);
    assert!(chunk.raw_payload.is_some());
    let v: serde_json::Value = serde_json::from_str(chunk.raw_payload.as_ref().unwrap()).unwrap();
    assert!(v.get("id").is_some());
}

#[test]
fn parse_openai_done() {
    let chunk = parse_openai_sse_line("data: [DONE]").unwrap().unwrap();
    assert!(chunk.done);
}

/// The two frames the independent probe compared fold identically, so the
/// parser must carry per-field presence: `completion_tokens` absent is not
/// an observed zero.
#[test]
fn usage_presence_distinguishes_absent_from_explicit_zero() {
    use openproxy_types::UsagePresence;

    let absent = parse_openai_sse_line(
        r#"data: {"id":"c1","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{},"finish_reason":null}],"usage":{"prompt_tokens":17,"total_tokens":17}}"#,
    )
    .unwrap()
    .unwrap();
    assert_eq!(absent.usage.as_ref().unwrap().prompt_tokens, 17);
    // The struct default fills the missing field with 0 ...
    assert_eq!(absent.usage.as_ref().unwrap().completion_tokens, 0);
    // ... but presence records that it never arrived.
    assert_eq!(
        absent.usage_presence,
        UsagePresence {
            prompt: true,
            completion: false,
            total: true,
            cached: false,
        }
    );

    let explicit_zero = parse_openai_sse_line(
        r#"data: {"id":"c1","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{},"finish_reason":null}],"usage":{"prompt_tokens":17,"total_tokens":17,"completion_tokens":0}}"#,
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        explicit_zero.usage_presence,
        UsagePresence {
            prompt: true,
            completion: true,
            total: true,
            cached: false,
        }
    );
}

#[test]
fn usage_presence_marks_cache_details_and_absent_usage() {
    use openproxy_types::UsagePresence;

    let cached = parse_openai_sse_line(
        r#"data: {"id":"c1","object":"chat.completion.chunk","created":0,"model":"m","choices":[],"usage":{"prompt_tokens":40,"completion_tokens":2,"total_tokens":42,"prompt_tokens_details":{"cached_tokens":32}}}"#,
    )
    .unwrap()
    .unwrap();
    assert!(cached.usage_presence.cached);
    assert!(cached.usage_presence.prompt);

    let no_usage = parse_openai_sse_line(
        r#"data: {"id":"c1","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{"content":"x"},"finish_reason":null}]}"#,
    )
    .unwrap()
    .unwrap();
    assert_eq!(no_usage.usage_presence, UsagePresence::none());
}

#[test]
fn parse_openai_empty_line() {
    assert!(parse_openai_sse_line("").unwrap().is_none());
}

#[test]
fn parse_openai_comment() {
    assert!(
        parse_openai_sse_line(": this is a comment")
            .unwrap()
            .is_none()
    );
}

#[test]
fn openai_line_without_data_prefix_returns_none() {
    assert!(
        parse_openai_sse_line("event: some_event")
            .unwrap()
            .is_none()
    );
    assert!(parse_openai_sse_line("id: 12345").unwrap().is_none());
    assert!(parse_openai_sse_line("retry: 5000").unwrap().is_none());
    assert!(
        parse_openai_sse_line("random text without prefix")
            .unwrap()
            .is_none()
    );
}

#[test]
fn openai_line_with_event_prefix_ignored() {
    assert!(parse_openai_sse_line("event: message").unwrap().is_none());
    assert!(
        parse_openai_sse_line("event: completion")
            .unwrap()
            .is_none()
    );
}

#[test]
fn openai_line_with_crlf_ending() {
    let line = "data: {\"id\":\"x\",\"object\":\"chat.completion.chunk\",\"created\":0,\"model\":\"gpt-4\",\"choices\":[]}\r\n";
    let chunk = parse_openai_sse_line(line).unwrap().unwrap();
    assert!(!chunk.done);
}

#[test]
fn openai_done_with_crlf() {
    let chunk = parse_openai_sse_line("data: [DONE]\r\n").unwrap().unwrap();
    assert!(chunk.done);
}

#[test]
fn openai_long_line() {
    let long_content = "x".repeat(10_000);
    let payload = serde_json::json!({"content": long_content});
    let line = format!("data: {}", serde_json::to_string(&payload).unwrap());
    let chunk = parse_openai_sse_line(&line).unwrap().unwrap();
    assert!(!chunk.done);
    let v: serde_json::Value = serde_json::from_str(chunk.raw_payload.as_ref().unwrap()).unwrap();
    assert_eq!(v["content"].as_str().unwrap().len(), 10_000);
}

#[test]
fn openai_unicode_content() {
    let payload = serde_json::json!({"content": "こんにちは世界 🌍 ñ ü ö ä"});
    let line = format!("data: {}", serde_json::to_string(&payload).unwrap());
    let chunk = parse_openai_sse_line(&line).unwrap().unwrap();
    let v: serde_json::Value = serde_json::from_str(chunk.raw_payload.as_ref().unwrap()).unwrap();
    assert_eq!(v["content"].as_str().unwrap(), "こんにちは世界 🌍 ñ ü ö ä");
}

#[test]
fn openai_malformed_json_returns_error() {
    // The fast path only parses payloads that mention the probed keys;
    // use a payload with `usage` so it still reaches the JSON parser.
    let result = parse_openai_sse_line(r#"data: {"usage": not valid json}"#);
    assert!(result.is_err(), "malformed JSON should produce an error");
    match result {
        Err(CoreError::Parse(_)) => {} // expected
        Err(other) => panic!("expected Parse error, got: {other}"),
        Ok(_) => panic!("expected error, got Ok"),
    }
}

#[test]
fn openai_multiple_sequential_lines_processed_independently() {
    let lines = vec![
        r#"data: {"id":"1","object":"chat.completion.chunk","created":0,"model":"gpt-4","choices":[{"index":0,"delta":{"role":"assistant"},"finish_reason":null}]}"#,
        r#"data: {"id":"1","object":"chat.completion.chunk","created":0,"model":"gpt-4","choices":[{"index":0,"delta":{"content":"Hello"},"finish_reason":null}]}"#,
        r#"data: {"id":"1","object":"chat.completion.chunk","created":0,"model":"gpt-4","choices":[{"index":0,"delta":{"content":" world"},"finish_reason":null}]}"#,
        "data: [DONE]",
    ];
    let mut contents = Vec::new();
    for line in lines {
        let chunk = parse_openai_sse_line(line).unwrap().unwrap();
        if chunk.done {
            break;
        }
        if let Some(ref raw) = chunk.raw_payload {
            let v: serde_json::Value = serde_json::from_str(raw).unwrap();
            if let Some(content) = v["choices"][0]["delta"]["content"].as_str() {
                contents.push(content.to_string());
            }
        }
    }
    assert_eq!(contents.join(""), "Hello world");
}

#[test]
fn openai_usage_in_chunk() {
    let payload = serde_json::json!({
        "id": "x",
        "object": "chat.completion.chunk",
        "created": 0,
        "model": "gpt-4",
        "choices": [{"index": 0, "delta": {}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 10, "completion_tokens": 20, "total_tokens": 30}
    });
    let line = format!("data: {}", serde_json::to_string(&payload).unwrap());
    let chunk = parse_openai_sse_line(&line).unwrap().unwrap();
    assert!(chunk.usage.is_some());
    let u = chunk.usage.unwrap();
    assert_eq!(u.prompt_tokens, 10);
    assert_eq!(u.completion_tokens, 20);
    assert_eq!(u.total_tokens, 30);
}

#[test]
fn openai_data_prefix_with_extra_spaces() {
    let line = r#"data:  {"id":"x","object":"chat.completion.chunk","created":0,"model":"gpt-4","choices":[]}"#;
    let chunk = parse_openai_sse_line(line).unwrap().unwrap();
    assert!(!chunk.done);
}

#[test]
fn openai_only_whitespace_line() {
    assert!(parse_openai_sse_line("   \t  ").unwrap().is_none());
}

#[test]
fn openai_sse_parses_cached_tokens() {
    let line = r#"data: {"choices":[],"usage":{"prompt_tokens":1200,"completion_tokens":300,"total_tokens":1500,"prompt_tokens_details":{"cached_tokens":1000}}}"#;
    let chunk = parse_openai_sse_line(line).unwrap().unwrap();
    let usage = chunk.usage.expect("usage should be parsed");
    assert_eq!(usage.prompt_tokens, 1200);
    assert_eq!(usage.completion_tokens, 300);
    assert_eq!(
        usage
            .prompt_tokens_details
            .as_ref()
            .and_then(|d| d.cached_tokens),
        Some(1000)
    );
}

#[test]
fn openai_sse_parses_prompt_cache_hit_tokens() {
    let line = r#"data: {"choices":[],"usage":{"prompt_tokens":9669,"completion_tokens":1820,"total_tokens":11489,"prompt_cache_hit_tokens":5120,"cached_tokens":0}}"#;
    let chunk = parse_openai_sse_line(line).unwrap().unwrap();
    let usage = chunk.usage.expect("usage should be parsed");
    assert_eq!(usage.prompt_tokens, 9669);
    assert_eq!(
        usage
            .prompt_tokens_details
            .as_ref()
            .and_then(|d| d.cached_tokens),
        Some(5120)
    );
}

#[test]
fn openai_usage_accepts_mixed_openai_and_anthropic_style_keys() {
    // Free-tier gateways emit both naming styles in one usage object;
    // serde's derive rejects the pair as `duplicate field`.
    let line = r#"data: {"choices":[],"usage":{"prompt_tokens":1200,"input_tokens":1200,"completion_tokens":300,"output_tokens":300,"total_tokens":1500}}"#;
    let chunk = parse_openai_sse_line(line).unwrap().unwrap();
    let usage = chunk.usage.expect("usage should be parsed");
    assert_eq!(usage.prompt_tokens, 1200);
    assert_eq!(usage.completion_tokens, 300);
    assert_eq!(usage.total_tokens, 1500);
}

#[test]
fn openai_usage_duplicate_key_collapses_to_last() {
    let line = r#"data: {"choices":[],"usage":{"prompt_tokens":900,"prompt_tokens":1200,"completion_tokens":300,"total_tokens":1500}}"#;
    let chunk = parse_openai_sse_line(line).unwrap().unwrap();
    let usage = chunk.usage.expect("usage should be parsed");
    assert_eq!(usage.prompt_tokens, 1200);
}

#[test]
fn openai_chunk_duplicate_top_level_keys_collapse() {
    let line = r#"data: {"usage":{"prompt_tokens":1},"usage":{"prompt_tokens":2},"choices":[]}"#;
    let chunk = parse_openai_sse_line(line).unwrap().unwrap();
    let usage = chunk.usage.expect("usage should be parsed");
    assert_eq!(usage.prompt_tokens, 2);
}
