use super::parse_gemini_sse_line_test as parse_gemini_sse_line;
use openproxy_types::error::CoreError;

#[test]
fn parse_gemini_data_line() {
    let line = r#"data: {"candidates":[{"content":{"parts":[{"text":"Hello"}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":10,"candidatesTokenCount":5,"totalTokenCount":15}}"#;
    let chunk = parse_gemini_sse_line(line, "test-id", 0, "gemini-pro")
        .unwrap()
        .unwrap();
    assert!(!chunk.done);
    let choice = &chunk.payload["choices"][0];
    assert_eq!(choice["delta"]["content"].as_str().unwrap(), "Hello");
    assert_eq!(choice["finish_reason"].as_str().unwrap(), "stop");
    assert!(chunk.usage.is_some());
    let u = chunk.usage.unwrap();
    assert_eq!(u.prompt_tokens, 10);
    assert_eq!(u.completion_tokens, 5);
}

#[test]
fn parse_gemini_done() {
    let chunk = parse_gemini_sse_line("data: [DONE]", "id", 0, "m")
        .unwrap()
        .unwrap();
    assert!(chunk.done);
}

#[test]
fn gemini_line_without_data_prefix_returns_none() {
    assert!(
        parse_gemini_sse_line("event: some_event", "id", 0, "m")
            .unwrap()
            .is_none()
    );
    assert!(
        parse_gemini_sse_line("id: 12345", "id", 0, "m")
            .unwrap()
            .is_none()
    );
}

#[test]
fn gemini_line_with_crlf_ending() {
    let line = "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"Hi\"}]}}]}\r\n";
    let chunk = parse_gemini_sse_line(line, "test", 0, "gemini")
        .unwrap()
        .unwrap();
    assert!(!chunk.done);
    assert_eq!(
        chunk.payload["choices"][0]["delta"]["content"]
            .as_str()
            .unwrap(),
        "Hi"
    );
}

#[test]
fn gemini_done_with_crlf() {
    let chunk = parse_gemini_sse_line("data: [DONE]\r\n", "id", 0, "m")
        .unwrap()
        .unwrap();
    assert!(chunk.done);
}

#[test]
fn gemini_empty_line() {
    assert!(parse_gemini_sse_line("", "id", 0, "m").unwrap().is_none());
}

#[test]
fn gemini_comment_line() {
    assert!(
        parse_gemini_sse_line(": this is a comment", "id", 0, "m")
            .unwrap()
            .is_none()
    );
}

#[test]
fn gemini_malformed_json_returns_error() {
    let result = parse_gemini_sse_line("data: {not json}", "id", 0, "m");
    assert!(result.is_err(), "malformed JSON should produce an error");
    match result {
        Err(CoreError::Parse(_)) => {} // expected
        Err(other) => panic!("expected Parse error, got: {other}"),
        Ok(_) => panic!("expected error, got Ok"),
    }
}

#[test]
fn gemini_no_candidates_in_payload() {
    let line = r#"data: {"usageMetadata":{"promptTokenCount":1,"candidatesTokenCount":0,"totalTokenCount":1}}"#;
    let chunk = parse_gemini_sse_line(line, "id", 0, "m").unwrap().unwrap();
    assert!(!chunk.done);
    let delta = &chunk.payload["choices"][0]["delta"];
    assert!(delta.get("content").is_none() || delta["content"].as_str().unwrap_or("").is_empty());
}

#[test]
fn gemini_multiple_text_parts_concatenated() {
    let line =
        r#"data: {"candidates":[{"content":{"parts":[{"text":"Hello "},{"text":"World"}]}}]}"#;
    let chunk = parse_gemini_sse_line(line, "id", 0, "m").unwrap().unwrap();
    assert_eq!(
        chunk.payload["choices"][0]["delta"]["content"]
            .as_str()
            .unwrap(),
        "Hello World"
    );
}

#[test]
fn gemini_finish_reason_max_tokens_maps_to_length() {
    let line = r#"data: {"candidates":[{"content":{"parts":[]},"finishReason":"MAX_TOKENS"}]}"#;
    let chunk = parse_gemini_sse_line(line, "id", 0, "m").unwrap().unwrap();
    assert_eq!(
        chunk.payload["choices"][0]["finish_reason"]
            .as_str()
            .unwrap(),
        "length"
    );
}

#[test]
fn gemini_finish_reason_safety_maps_to_content_filter() {
    let line = r#"data: {"candidates":[{"content":{"parts":[]},"finishReason":"SAFETY"}]}"#;
    let chunk = parse_gemini_sse_line(line, "id", 0, "m").unwrap().unwrap();
    assert_eq!(
        chunk.payload["choices"][0]["finish_reason"]
            .as_str()
            .unwrap(),
        "content_filter"
    );
}

#[test]
fn gemini_long_line() {
    let long_text = "y".repeat(10_000);
    let payload = serde_json::json!({"candidates":[{"content":{"parts":[{"text": long_text}]}}]});
    let line = format!("data: {}", serde_json::to_string(&payload).unwrap());
    let chunk = parse_gemini_sse_line(&line, "id", 0, "gemini")
        .unwrap()
        .unwrap();
    assert_eq!(
        chunk.payload["choices"][0]["delta"]["content"]
            .as_str()
            .unwrap()
            .len(),
        10_000
    );
}

#[test]
fn gemini_unicode_content() {
    let payload =
        serde_json::json!({"candidates":[{"content":{"parts":[{"text":"日本語テスト 🎉"}]}}]});
    let line = format!("data: {}", serde_json::to_string(&payload).unwrap());
    let chunk = parse_gemini_sse_line(&line, "id", 0, "gemini")
        .unwrap()
        .unwrap();
    assert_eq!(
        chunk.payload["choices"][0]["delta"]["content"]
            .as_str()
            .unwrap(),
        "日本語テスト 🎉"
    );
}

#[test]
fn gemini_chunk_metadata_fields() {
    let payload = serde_json::json!({"candidates":[{"content":{"parts":[{"text":"hi"}]}}]});
    let line = format!("data: {}", serde_json::to_string(&payload).unwrap());
    let chunk = parse_gemini_sse_line(&line, "chunk-42", 1_234_567_890, "gemini-pro")
        .unwrap()
        .unwrap();
    assert_eq!(chunk.payload["id"].as_str().unwrap(), "chunk-42");
    assert_eq!(chunk.payload["created"].as_u64().unwrap(), 1_234_567_890);
    assert_eq!(chunk.payload["model"].as_str().unwrap(), "gemini-pro");
    assert_eq!(
        chunk.payload["object"].as_str().unwrap(),
        "chat.completion.chunk"
    );
}

#[test]
fn gemini_usage_without_finish_reason() {
    let line = r#"data: {"candidates":[{"content":{"parts":[{"text":"a"}]}}],"usageMetadata":{"promptTokenCount":3,"candidatesTokenCount":7,"totalTokenCount":10}}"#;
    let chunk = parse_gemini_sse_line(line, "id", 0, "m").unwrap().unwrap();
    assert!(chunk.usage.is_some());
    let u = chunk.usage.unwrap();
    assert_eq!(u.prompt_tokens, 3);
    assert_eq!(u.completion_tokens, 7);
    assert_eq!(u.total_tokens, 10);
    assert!(chunk.payload["choices"][0]["finish_reason"].is_null());
}

#[test]
fn gemini_usage_from_response_wrapper_and_snake_case_aliases() {
    // The Gemini adapter accepts a `response` envelope and snake_case
    // keys; usage parsing must accept the same shapes instead of only the
    // root-level camelCase `usageMetadata`.
    let wrapped = r#"data: {"response":{"candidates":[{"content":{"parts":[{"text":"hi"}]}}],"usageMetadata":{"promptTokenCount":11,"candidatesTokenCount":4,"totalTokenCount":15,"cachedContentTokenCount":8}}}"#;
    let chunk = parse_gemini_sse_line(wrapped, "id", 0, "m")
        .unwrap()
        .unwrap();
    let u = chunk.usage.expect("wrapper usage");
    assert_eq!(u.prompt_tokens, 11);
    assert_eq!(u.completion_tokens, 4);
    assert_eq!(u.total_tokens, 15);
    assert_eq!(
        u.prompt_tokens_details
            .as_ref()
            .and_then(|d| d.cached_tokens),
        Some(8)
    );
    assert_eq!(
        chunk.usage_presence,
        openproxy_types::UsagePresence {
            prompt: true,
            completion: true,
            total: true,
            cached: true,
        }
    );

    let snake = r#"data: {"usage_metadata":{"prompt_token_count":9,"candidates_token_count":3,"total_token_count":12,"cached_content_token_count":2}}"#;
    let chunk = parse_gemini_sse_line(snake, "id", 0, "m").unwrap().unwrap();
    let u = chunk.usage.expect("snake_case usage");
    assert_eq!(u.prompt_tokens, 9);
    assert_eq!(u.completion_tokens, 3);
    assert_eq!(u.total_tokens, 12);
    assert!(chunk.usage_presence.cached);
}

#[test]
fn gemini_dual_camel_and_snake_case_in_one_object_parses() {
    // The review probe saw `duplicate field` when both spellings arrived
    // in the same usage object (a `#[serde(alias)]` artifact). The frame
    // must parse, with camelCase winning.
    let line = r#"data: {"usageMetadata":{"promptTokenCount":47,"prompt_token_count":47,"candidatesTokenCount":0,"totalTokenCount":47}}"#;
    let chunk = parse_gemini_sse_line(line, "id", 0, "m")
        .expect("both spellings must parse")
        .expect("chunk");
    let u = chunk.usage.expect("usage");
    assert_eq!(u.prompt_tokens, 47);
    assert_eq!(u.completion_tokens, 0);
    assert_eq!(u.total_tokens, 47);
    assert!(
        chunk.usage_presence.completion,
        "the explicit zero is present"
    );
    assert_eq!(u.prompt_tokens, 47, "camelCase takes canonical precedence");
}

#[test]
fn gemini_dual_usage_metadata_and_usage_metadata_keys_parse() {
    // Both `usageMetadata` and `usage_metadata` present at the top level:
    // camelCase is canonical, the snake_case one is not a hard error.
    let line = r#"data: {"usageMetadata":{"promptTokenCount":5,"candidatesTokenCount":2,"totalTokenCount":7},"usage_metadata":{"prompt_token_count":9,"candidates_token_count":3,"total_token_count":12}}"#;
    let chunk = parse_gemini_sse_line(line, "id", 0, "m").unwrap().unwrap();
    let u = chunk.usage.expect("usage");
    assert_eq!(
        (u.prompt_tokens, u.completion_tokens, u.total_tokens),
        (5, 2, 7)
    );
}

#[test]
fn gemini_partial_usage_keeps_observed_fields_out_of_the_wire() {
    // Partial metadata (prompt+total, no candidates) must not fabricate a
    // completion, but the counters that did arrive are still observations:
    // they stay in the internal usage for the fold/record while the frame
    // keeps carrying no usage block, exactly as before.
    let line = r#"data: {"usageMetadata":{"promptTokenCount":5,"totalTokenCount":5}}"#;
    let chunk = parse_gemini_sse_line(line, "id", 0, "m").unwrap().unwrap();
    assert!(
        chunk.payload.get("usage").is_none(),
        "the wire must not gain a partial usage block"
    );
    assert_eq!(
        chunk.usage_presence,
        openproxy_types::UsagePresence {
            prompt: true,
            completion: false,
            total: true,
            cached: false,
        }
    );
    let u = chunk
        .usage
        .expect("internal usage keeps the observed fields");
    assert_eq!(u.prompt_tokens, 5);
    assert_eq!(u.total_tokens, 5);
}

#[test]
fn gemini_cache_only_frame_keeps_prompt_and_cached_observation() {
    // 47 prompt + 31 cached with no candidates counter: the review probe
    // saw both dropped. They must survive internally and stay flagged.
    let line = r#"data: {"usageMetadata":{"promptTokenCount":47,"cachedContentTokenCount":31}}"#;
    let chunk = parse_gemini_sse_line(line, "id", 0, "m").unwrap().unwrap();
    assert!(chunk.payload.get("usage").is_none());
    assert_eq!(
        chunk.usage_presence,
        openproxy_types::UsagePresence {
            prompt: true,
            completion: false,
            total: false,
            cached: true,
        }
    );
    let u = chunk.usage.expect("internal usage");
    assert_eq!(u.prompt_tokens, 47);
    assert_eq!(
        u.prompt_tokens_details
            .as_ref()
            .and_then(|d| d.cached_tokens),
        Some(31)
    );
}

#[test]
fn gemini_split_cache_across_frames_is_not_lost() {
    // Real Gemini streams report the prompt on one frame and the cache
    // counter on a later one. Folding must keep both, and the presence
    // flags must be the union of what each frame declared.
    let first = r#"data: {"usageMetadata":{"promptTokenCount":47,"candidatesTokenCount":9,"totalTokenCount":56}}"#;
    let second = r#"data: {"candidates":[{"content":{"parts":[{"text":"hi"}]},"finishReason":"STOP"}],"usageMetadata":{"cachedContentTokenCount":31,"totalTokenCount":56}}"#;
    let (resp, presence) = crate::sse::parse_sse_stream_to_openai_response_with_presence(
        openproxy_types::TargetFormat::Gemini,
        &format!("{first}\n\n{second}\n\n"),
        "gemini-2.5-pro",
    )
    .unwrap();
    let u = resp.usage.expect("folded usage");
    assert_eq!(u.prompt_tokens, 47);
    assert_eq!(u.completion_tokens, 9);
    assert_eq!(
        u.prompt_tokens_details
            .as_ref()
            .and_then(|d| d.cached_tokens),
        Some(31),
        "cache counter from the later frame survives the fold"
    );
    assert_eq!(
        presence,
        openproxy_types::UsagePresence {
            prompt: true,
            completion: true,
            total: true,
            cached: true,
        }
    );
}

#[test]
fn gemini_explicit_zero_completion_stays_observed() {
    let line = r#"data: {"usageMetadata":{"promptTokenCount":7,"candidatesTokenCount":0,"totalTokenCount":7}}"#;
    let chunk = parse_gemini_sse_line(line, "id", 0, "m").unwrap().unwrap();
    let u = chunk.usage.expect("explicit zero completion");
    assert_eq!(u.completion_tokens, 0);
    assert!(chunk.usage_presence.prompt);
    assert!(chunk.usage_presence.completion);
}

#[test]
fn gemini_data_prefix_with_extra_spaces() {
    let line = r#"data:  {"candidates":[{"content":{"parts":[{"text":"ok"}]}}]}"#;
    let chunk = parse_gemini_sse_line(line, "id", 0, "m").unwrap().unwrap();
    assert_eq!(
        chunk.payload["choices"][0]["delta"]["content"]
            .as_str()
            .unwrap(),
        "ok"
    );
}

#[test]
fn gemini_only_whitespace_line() {
    assert!(
        parse_gemini_sse_line("   \t  ", "id", 0, "m")
            .unwrap()
            .is_none()
    );
}

#[test]
fn gemini_only_ellipsis_tokens_emits_liveness() {
    let line = r#"data: {"candidates":[{"content":{"parts":[]}}]}"#;
    let chunk = parse_gemini_sse_line(line, "id", 0, "m").unwrap().unwrap();
    assert!(chunk.is_liveness());
}

#[test]
fn gemini_empty_thought_emits_liveness() {
    let line = r#"data: {"candidates":[{"content":{"parts":[{"thought":true}]}}]}"#;
    let chunk = parse_gemini_sse_line(line, "id", 0, "m").unwrap().unwrap();
    assert!(chunk.is_liveness());
}

#[test]
fn gemini_empty_thought_empty_text_emits_liveness() {
    let line = r#"data: {"candidates":[{"content":{"parts":[{"thought":true,"text":""}]}}]}"#;
    let chunk = parse_gemini_sse_line(line, "id", 0, "m").unwrap().unwrap();
    assert!(chunk.is_liveness());
}

#[test]
fn gemini_empty_response_heartbeat_emits_liveness() {
    let line = r#"data: {"response":{"candidates":[{"content":{"parts":[]}}]}}"#;
    let chunk = parse_gemini_sse_line(line, "id", 0, "m").unwrap().unwrap();
    assert!(chunk.is_liveness());
}

#[test]
fn gemini_parts_with_non_text_fields_ignored() {
    let line =
        r#"data: {"candidates":[{"content":{"parts":[{"thought":true},{"text":"real answer"}]}}]}"#;
    let chunk = parse_gemini_sse_line(line, "id", 0, "m").unwrap().unwrap();
    assert_eq!(
        chunk.payload["choices"][0]["delta"]["content"]
            .as_str()
            .unwrap(),
        "real answer"
    );
}

/// `finish()` rebuilds the persisted message from `delta.content`, so
/// thought text landing there would corrupt the user's `content`.
#[test]
fn gemini_streaming_response_body_separates_thought_from_text() {
    let line = r#"data: {"candidates":[{"content":{"parts":[{"text":"r","thought":true},{"text":"a"}]}}]}"#;
    let chunk = parse_gemini_sse_line(line, "id", 0, "m").unwrap().unwrap();
    assert_eq!(
        chunk.delta_reasoning.as_deref(),
        Some("r"),
        "delta_reasoning must contain the thought:true text"
    );
    assert_eq!(
        chunk.payload["choices"][0]["delta"]["content"]
            .as_str()
            .unwrap(),
        "a",
        "the translated payload's delta.content must carry ONLY non-thought text"
    );
}

#[test]
fn gemini_streaming_function_call_translates_to_openai_tool_calls() {
    let line = r#"data: {"candidates":[{"content":{"parts":[{"functionCall":{"name":"get_weather","args":{"location":"Paris"}}}]},"finishReason":"STOP"}]}"#;
    let chunk = parse_gemini_sse_line(line, "chunk_123", 1000, "gemini-1.5-pro")
        .unwrap()
        .unwrap();
    assert!(!chunk.done);
    assert!(chunk.has_content);
    assert_eq!(chunk.stop_reason.as_deref(), Some("tool_calls"));

    let choice = &chunk.payload["choices"][0];
    assert_eq!(choice["finish_reason"].as_str().unwrap(), "tool_calls");
    let tool_calls = &choice["delta"]["tool_calls"];
    assert!(tool_calls.is_array());
    let tc = &tool_calls[0];
    assert_eq!(tc["index"].as_u64().unwrap(), 0);
    assert_eq!(tc["type"].as_str().unwrap(), "function");
    assert_eq!(tc["function"]["name"].as_str().unwrap(), "get_weather");
    assert_eq!(
        tc["function"]["arguments"].as_str().unwrap(),
        r#"{"location":"Paris"}"#
    );
    assert_eq!(chunk.delta_tool_calls.len(), 1);
    assert_eq!(chunk.delta_tool_calls[0]["function"]["name"], "get_weather");
}

#[test]
fn gemini_streaming_function_call_empty_and_null_arguments() {
    let line_empty_obj = r#"data: {"candidates":[{"content":{"parts":[{"functionCall":{"name":"f_empty","args":{}}}]},"finishReason":"STOP"}]}"#;
    let chunk1 = parse_gemini_sse_line(line_empty_obj, "c1", 1000, "gemini-1.5-flash")
        .unwrap()
        .unwrap();
    let tc1 = &chunk1.payload["choices"][0]["delta"]["tool_calls"][0];
    assert_eq!(tc1["function"]["name"], "f_empty");
    assert_eq!(tc1["function"]["arguments"], "{}");

    let line_omitted =
        r#"data: {"candidates":[{"content":{"parts":[{"functionCall":{"name":"f_no_args"}}]}}]}"#;
    let chunk2 = parse_gemini_sse_line(line_omitted, "c2", 1000, "gemini-1.5-flash")
        .unwrap()
        .unwrap();
    let tc2 = &chunk2.payload["choices"][0]["delta"]["tool_calls"][0];
    assert_eq!(tc2["function"]["name"], "f_no_args");
    assert_eq!(tc2["function"]["arguments"], "{}");

    let line_null = r#"data: {"candidates":[{"content":{"parts":[{"functionCall":{"name":"f_null","args":null}}]}}]}"#;
    let chunk3 = parse_gemini_sse_line(line_null, "c3", 1000, "gemini-1.5-flash")
        .unwrap()
        .unwrap();
    let tc3 = &chunk3.payload["choices"][0]["delta"]["tool_calls"][0];
    assert_eq!(tc3["function"]["name"], "f_null");
    println!(
        "chunk3 arguments for null args: {:?}",
        tc3["function"]["arguments"]
    );
}

#[test]
fn gemini_streaming_multiple_function_calls_in_one_chunk() {
    let line = r#"data: {"candidates":[{"content":{"parts":[
        {"functionCall":{"name":"get_weather","args":{"city":"Madrid"},"id":"call_madrid"}},
        {"functionCall":{"name":"get_time","args":{"tz":"UTC"},"id":"call_time"}},
        {"functionCall":{"name":"calc","args":{"expr":"2+2"}}}
    ]}}]}"#;
    let chunk = parse_gemini_sse_line(line, "c_multi", 1000, "gemini-1.5-pro")
        .unwrap()
        .unwrap();
    assert!(!chunk.done);
    assert!(chunk.has_content);
    assert_eq!(chunk.stop_reason.as_deref(), Some("tool_calls"));
    assert_eq!(chunk.delta_tool_calls.len(), 3);

    let tcs = chunk.payload["choices"][0]["delta"]["tool_calls"]
        .as_array()
        .unwrap();
    assert_eq!(tcs.len(), 3);
    assert_eq!(tcs[0]["index"], 0);
    assert_eq!(tcs[0]["id"], "call_madrid");
    assert_eq!(tcs[0]["function"]["name"], "get_weather");
    assert_eq!(tcs[1]["index"], 1);
    assert_eq!(tcs[1]["id"], "call_time");
    assert_eq!(tcs[1]["function"]["name"], "get_time");
    assert_eq!(tcs[2]["index"], 2);
    assert_eq!(tcs[2]["id"], "call_c_multi_2");
    assert_eq!(tcs[2]["function"]["name"], "calc");
}

#[test]
fn gemini_streaming_thought_and_text_with_function_call() {
    let line = r#"data: {"candidates":[{"content":{"parts":[
        {"text":"I should check the forecast first.","thought":true},
        {"text":"Checking weather for you..."},
        {"functionCall":{"name":"weather_lookup","args":{"loc":"Rome"}}}
    ]}}]}"#;
    let chunk = parse_gemini_sse_line(line, "c_mixed", 1000, "gemini-2.0")
        .unwrap()
        .unwrap();
    assert_eq!(
        chunk.delta_reasoning.as_deref(),
        Some("I should check the forecast first.")
    );
    let choice = &chunk.payload["choices"][0];
    assert_eq!(
        choice["delta"]["content"].as_str().unwrap(),
        "Checking weather for you..."
    );
    let tcs = choice["delta"]["tool_calls"].as_array().unwrap();
    assert_eq!(tcs.len(), 1);
    assert_eq!(tcs[0]["function"]["name"], "weather_lookup");
    assert_eq!(chunk.stop_reason.as_deref(), Some("tool_calls"));
}

#[test]
fn parse_gemini_inline_error_frame_returns_classified_upstream_error() {
    let line = r#"data: {"error":{"code":429,"message":"Resource has been exhausted","status":"RESOURCE_EXHAUSTED"}}"#;
    let Err(err) = parse_gemini_sse_line(line, "chunk-err", 0, "gemini-2.5-flash") else {
        panic!("inline error frame must fail instead of turning into liveness");
    };
    assert_eq!(err.http_status(), 429);
    let msg = err.to_string();
    assert!(msg.contains("gemini"), "unexpected error string: {msg}");
    assert!(
        msg.contains("Resource has been exhausted"),
        "unexpected error string: {msg}"
    );
}

#[test]
fn gemini_thought_signature_propagates_from_thought_part_cross_chunk_and_caches() {
    let line1 = r#"data: {"candidates":[{"content":{"parts":[{"thought":true,"text":"thinking","thoughtSignature":"sig_cross_chunk_99"}]}}]}"#;
    let line2 = r#"data: {"candidates":[{"content":{"parts":[{"functionCall":{"id":"call_cross_99","name":"ls","args":{}}}]},"finishReason":"STOP"}]}"#;
    let mut counter = 0u32;
    let mut pending_sig = None;
    let _ = super::parse_gemini_sse_line_with_sig(
        line1,
        "c1",
        0,
        "gemini-2.5-pro",
        &mut counter,
        &mut pending_sig,
    )
    .unwrap();
    assert_eq!(pending_sig.as_deref(), Some("sig_cross_chunk_99"));

    let chunk2 = super::parse_gemini_sse_line_with_sig(
        line2,
        "c2",
        0,
        "gemini-2.5-pro",
        &mut counter,
        &mut pending_sig,
    )
    .unwrap()
    .unwrap();
    let data = &chunk2.payload;
    let tc = &data["choices"][0]["delta"]["tool_calls"][0];
    assert_eq!(tc["thought_signature"], "sig_cross_chunk_99");
    assert_eq!(
        openproxy_adapters::adapters::thought_signature_cache::get_cached_thought_signature(
            "call_cross_99"
        )
        .as_deref(),
        Some("sig_cross_chunk_99")
    );
}
