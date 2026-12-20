use super::*;

#[test]
fn responses_output_text_delta_translates_to_chat_delta() {
    let mut state = ResponsesSseState::default();
    let line = r#"data: {"type":"response.output_text.delta","delta":"pong"}"#;

    let chunk = parse_responses_sse_stream_line(line, "chatcmpl_1", 123, "gpt-test", &mut state)
        .expect("parse")
        .expect("chunk");

    assert_eq!(
        chunk.payload_value()["choices"][0]["delta"]["content"].as_str(),
        Some("pong")
    );
    assert!(chunk.has_content);
}

#[test]
fn responses_completed_uses_nested_usage() {
    let mut state = ResponsesSseState::default();
    let line = r#"data: {"type":"response.completed","response":{"usage":{"prompt_tokens":2,"completion_tokens":3,"total_tokens":5}}}"#;

    let chunk = parse_responses_sse_stream_line(line, "chatcmpl_1", 123, "gpt-test", &mut state)
        .expect("parse")
        .expect("chunk");

    assert_eq!(
        chunk.payload["choices"][0]["finish_reason"].as_str(),
        Some("stop")
    );
    assert_eq!(chunk.usage.as_ref().map(|u| u.total_tokens), Some(5));
}

#[test]
fn responses_completed_with_input_output_tokens() {
    let mut state = ResponsesSseState::default();
    let line = r#"data: {"type":"response.completed","response":{"usage":{"input_tokens":61,"output_tokens":18,"total_tokens":79,"input_tokens_details":{"cached_tokens":12}}}}"#;

    let chunk = parse_responses_sse_stream_line(line, "chatcmpl_1", 123, "muse-spark", &mut state)
        .expect("parse")
        .expect("chunk");

    let usage = chunk.usage.expect("usage present");
    assert_eq!(usage.prompt_tokens, 61);
    assert_eq!(usage.completion_tokens, 18);
    assert_eq!(usage.total_tokens, 79);
    assert_eq!(
        usage
            .prompt_tokens_details
            .as_ref()
            .and_then(|d| d.cached_tokens),
        Some(12)
    );
    assert_eq!(state.usage.as_ref().map(|u| u.completion_tokens), Some(18));
}

#[test]
fn responses_completed_omitted_total_derives_wire_total_only() {
    let mut state = ResponsesSseState::default();
    let line = r#"data: {"type":"response.completed","response":{"usage":{"input_tokens":61,"output_tokens":18}}}"#;

    let chunk = parse_responses_sse_stream_line(line, "chatcmpl_1", 123, "muse-spark", &mut state)
        .expect("parse")
        .expect("chunk");

    assert_eq!(chunk.payload["usage"]["prompt_tokens"].as_u64(), Some(61));
    assert_eq!(
        chunk.payload["usage"]["completion_tokens"].as_u64(),
        Some(18)
    );
    assert_eq!(chunk.payload["usage"]["total_tokens"].as_u64(), Some(79));

    let raw = chunk.usage.expect("usage present");
    assert_eq!(raw.total_tokens, 0);
    assert!(chunk.usage_presence.prompt);
    assert!(chunk.usage_presence.completion);
    assert!(!chunk.usage_presence.total);

    let snapshot = state.usage.as_ref().expect("state usage");
    assert_eq!(snapshot.total_tokens, 0);
    assert!(state.usage_presence.prompt);
    assert!(state.usage_presence.completion);
    assert!(!state.usage_presence.total);
}

#[test]
fn responses_completed_omitted_total_with_missing_addend_keeps_prior_wire() {
    let mut state = ResponsesSseState::default();
    let line = r#"data: {"type":"response.completed","response":{"usage":{"input_tokens":61}}}"#;

    let chunk = parse_responses_sse_stream_line(line, "chatcmpl_1", 123, "muse-spark", &mut state)
        .expect("parse")
        .expect("chunk");

    assert_eq!(chunk.payload["usage"]["total_tokens"].as_u64(), Some(61));

    let raw = chunk.usage.expect("usage present");
    assert_eq!(raw.total_tokens, 0);
    assert_eq!(raw.completion_tokens, 0);
    assert!(chunk.usage_presence.prompt);
    assert!(!chunk.usage_presence.completion);
    assert!(!chunk.usage_presence.total);
    assert_eq!(
        state.usage.as_ref().map(|u| u.total_tokens),
        Some(0),
        "internal snapshot must not synthesize a total"
    );
    assert!(!state.usage_presence.total);
}

#[test]
fn responses_completed_explicit_zero_total_is_transmitted_intact() {
    let mut state = ResponsesSseState::default();
    let line = r#"data: {"type":"response.completed","response":{"usage":{"input_tokens":61,"output_tokens":18,"total_tokens":0}}}"#;

    let chunk = parse_responses_sse_stream_line(line, "chatcmpl_1", 123, "muse-spark", &mut state)
        .expect("parse")
        .expect("chunk");

    assert_eq!(chunk.payload["usage"]["total_tokens"].as_u64(), Some(0));

    let raw = chunk.usage.expect("usage present");
    assert_eq!(raw.total_tokens, 0);
    assert!(chunk.usage_presence.total);
    assert_eq!(state.usage.as_ref().map(|u| u.total_tokens), Some(0));
    assert!(state.usage_presence.total);
}

#[test]
fn responses_completed_positive_total_is_transmitted_intact() {
    let mut state = ResponsesSseState::default();
    let line = r#"data: {"type":"response.completed","response":{"usage":{"input_tokens":61,"output_tokens":18,"total_tokens":79}}}"#;

    let chunk = parse_responses_sse_stream_line(line, "chatcmpl_1", 123, "muse-spark", &mut state)
        .expect("parse")
        .expect("chunk");

    assert_eq!(chunk.payload["usage"]["total_tokens"].as_u64(), Some(79));

    let raw = chunk.usage.expect("usage present");
    assert_eq!(raw.total_tokens, 79);
    assert!(chunk.usage_presence.total);
    assert_eq!(state.usage.as_ref().map(|u| u.total_tokens), Some(79));
    assert!(state.usage_presence.total);
}

#[test]
fn responses_done_carries_persisted_usage_from_prior_event() {
    let mut state = ResponsesSseState::default();
    let line1 = r#"data: {"type":"response.output_item.done","usage":{"input_tokens":100,"output_tokens":25}}"#;
    let _ = parse_responses_sse_stream_line(line1, "chatcmpl_1", 123, "muse-spark", &mut state)
        .expect("parse");

    assert_eq!(state.usage.as_ref().map(|u| u.completion_tokens), Some(25));

    let line_done = "data: [DONE]";
    let chunk =
        parse_responses_sse_stream_line(line_done, "chatcmpl_1", 123, "muse-spark", &mut state)
            .expect("parse")
            .expect("done chunk");

    assert!(chunk.done);
    assert_eq!(chunk.usage.as_ref().map(|u| u.completion_tokens), Some(25));
}

#[test]
fn responses_tool_call_start_and_delta_by_item_id() {
    let mut state = ResponsesSseState::default();
    let line_add = r#"data: {"type":"response.output_item.added","item":{"id":"fc_001","call_id":"call_abc","type":"function_call","name":"get_weather","arguments":""}}"#;
    let chunk_start =
        parse_responses_sse_stream_line(line_add, "c1", 123, "muse-spark", &mut state)
            .expect("parse")
            .expect("chunk");

    assert_eq!(
        chunk_start.payload["choices"][0]["delta"]["tool_calls"][0]["id"].as_str(),
        Some("call_abc")
    );
    assert_eq!(
        chunk_start.payload["choices"][0]["delta"]["tool_calls"][0]["function"]["name"].as_str(),
        Some("get_weather")
    );

    let line_delta = r#"data: {"type":"response.function_call_arguments.delta","item_id":"fc_001","delta":"{\"city\":\"Madrid\"}"}"#;
    let chunk_delta =
        parse_responses_sse_stream_line(line_delta, "c1", 123, "muse-spark", &mut state)
            .expect("parse")
            .expect("chunk");

    assert_eq!(
        chunk_delta.payload["choices"][0]["delta"]["tool_calls"][0]["index"].as_u64(),
        Some(0)
    );
    assert_eq!(
        chunk_delta.payload["choices"][0]["delta"]["tool_calls"][0]["function"]["arguments"]
            .as_str(),
        Some("{\"city\":\"Madrid\"}")
    );
}

#[test]
fn responses_parallel_tool_calls_interleaved() {
    let mut state = ResponsesSseState::default();
    let l1 = r#"data: {"type":"response.output_item.added","item":{"id":"fc_1","call_id":"call_1","type":"function_call","name":"tool_a","arguments":""}}"#;
    let _ =
        parse_responses_sse_stream_line(l1, "c1", 123, "muse-spark", &mut state).expect("parse");

    let l2 = r#"data: {"type":"response.output_item.added","item":{"id":"fc_2","call_id":"call_2","type":"function_call","name":"tool_b","arguments":""}}"#;
    let _ =
        parse_responses_sse_stream_line(l2, "c1", 123, "muse-spark", &mut state).expect("parse");

    let l3 = r#"data: {"type":"response.function_call_arguments.delta","item_id":"fc_2","delta":"arg_b"}"#;
    let chunk_b = parse_responses_sse_stream_line(l3, "c1", 123, "muse-spark", &mut state)
        .expect("parse")
        .expect("chunk");
    assert_eq!(
        chunk_b.payload["choices"][0]["delta"]["tool_calls"][0]["index"].as_u64(),
        Some(1)
    );

    let l4 = r#"data: {"type":"response.function_call_arguments.delta","item_id":"fc_1","delta":"arg_a"}"#;
    let chunk_a = parse_responses_sse_stream_line(l4, "c1", 123, "muse-spark", &mut state)
        .expect("parse")
        .expect("chunk");
    assert_eq!(
        chunk_a.payload["choices"][0]["delta"]["tool_calls"][0]["index"].as_u64(),
        Some(0)
    );
}

#[test]
fn responses_function_call_arguments_done_fills_missing_delta() {
    let mut state = ResponsesSseState::default();
    let l1 = r#"data: {"type":"response.output_item.added","item":{"id":"fc_1","call_id":"call_1","type":"function_call","name":"tool_a","arguments":""}}"#;
    let _ =
        parse_responses_sse_stream_line(l1, "c1", 123, "muse-spark", &mut state).expect("parse");

    let l2 = r#"data: {"type":"response.function_call_arguments.done","item_id":"fc_1","arguments":"{\"param\":\"val\"}"}"#;
    let chunk = parse_responses_sse_stream_line(l2, "c1", 123, "muse-spark", &mut state)
        .expect("parse")
        .expect("chunk");

    assert_eq!(
        chunk.payload["choices"][0]["delta"]["tool_calls"][0]["index"].as_u64(),
        Some(0)
    );
    assert_eq!(
        chunk.payload["choices"][0]["delta"]["tool_calls"][0]["function"]["arguments"].as_str(),
        Some("{\"param\":\"val\"}")
    );

    let l3 = r#"data: {"type":"response.output_item.done","item":{"id":"fc_1","call_id":"call_1","type":"function_call","arguments":"{\"param\":\"val\"}"}}"#;
    let chunk_done =
        parse_responses_sse_stream_line(l3, "c1", 123, "muse-spark", &mut state).expect("parse");
    assert!(chunk_done.is_none());
}

#[test]
fn responses_reasoning_delta_emits_reasoning_content() {
    let mut state = ResponsesSseState::default();
    let line = r#"data: {"type":"response.reasoning_text.delta","delta":"thinking step"}"#;
    let chunk = parse_responses_sse_stream_line(line, "c1", 123, "muse-spark", &mut state)
        .expect("parse")
        .expect("chunk");

    assert_eq!(
        chunk.payload_value()["choices"][0]["delta"]["reasoning_content"].as_str(),
        Some("thinking step")
    );
    assert_eq!(chunk.delta_reasoning.as_deref(), Some("thinking step"));
}

#[test]
fn responses_incomplete_max_tokens_sets_length_stop_reason() {
    let mut state = ResponsesSseState::default();
    let line = r#"data: {"type":"response.incomplete","response":{"incomplete_details":{"reason":"max_output_tokens"}}}"#;
    let chunk = parse_responses_sse_stream_line(line, "c1", 123, "muse-spark", &mut state)
        .expect("parse")
        .expect("chunk");

    assert_eq!(
        chunk.payload["choices"][0]["finish_reason"].as_str(),
        Some("length")
    );
}

#[test]
fn responses_response_created_emits_liveness() {
    let mut state = ResponsesSseState::default();
    let line = r#"data: {"type":"response.created","response":{"id":"resp_123","error":null}}"#;
    let chunk = parse_responses_sse_stream_line(line, "c1", 123, "muse-spark", &mut state)
        .expect("should not error on null response.error")
        .expect("response.created should yield a liveness chunk");
    assert!(chunk.is_liveness());
}

#[test]
fn responses_reasoning_item_added_emits_liveness() {
    let mut state = ResponsesSseState::default();
    let line =
        r#"data: {"type":"response.output_item.added","item":{"id":"item_1","type":"reasoning"}}"#;
    let chunk = parse_responses_sse_stream_line(line, "c1", 123, "gpt-6.1-sol", &mut state)
        .expect("parse")
        .expect("reasoning output item should yield a liveness chunk");
    assert!(chunk.is_liveness());
}

#[test]
fn responses_empty_reasoning_delta_emits_liveness() {
    let mut state = ResponsesSseState::default();
    let line = r#"data: {"type":"response.reasoning_text.delta","delta":""}"#;
    let chunk = parse_responses_sse_stream_line(line, "c1", 123, "gpt-6.1-sol", &mut state)
        .expect("parse")
        .expect("empty reasoning delta should yield a liveness chunk");
    assert!(chunk.is_liveness());
}

#[test]
fn test_responses_sse_exhaustive_cached_tokens() {
    let mut state = ResponsesSseState::default();
    let line1 = r#"data: {"type":"response.completed","response":{"usage":{"input_tokens":100,"output_tokens":20,"prompt_cache_hit_tokens":512,"cached_tokens":0}}}"#;
    let chunk1 = parse_responses_sse_stream_line(line1, "c1", 123, "gpt-4o", &mut state)
        .expect("parse")
        .expect("chunk");
    let u1 = chunk1.usage.expect("usage");
    assert_eq!(
        u1.prompt_tokens_details
            .as_ref()
            .and_then(|d| d.cached_tokens),
        Some(512)
    );

    let mut state2 = ResponsesSseState::default();
    let line2 = r#"data: {"type":"response.completed","response":{"usage":{"input_tokens":100,"output_tokens":20,"input_tokens_details":{"cache_read_input_tokens":256}}}}"#;
    let chunk2 = parse_responses_sse_stream_line(line2, "c1", 123, "gpt-4o", &mut state2)
        .expect("parse")
        .expect("chunk");
    let u2 = chunk2.usage.expect("usage");
    assert_eq!(
        u2.prompt_tokens_details
            .as_ref()
            .and_then(|d| d.cached_tokens),
        Some(256)
    );

    let mut state3 = ResponsesSseState::default();
    let line3 = r#"data: {"type":"response.completed","response":{"usage":{"input_tokens":100,"output_tokens":20,"prompt_tokens_details":{"cached_tokens":0,"cache_read_input_tokens":128}}}}"#;
    let chunk3 = parse_responses_sse_stream_line(line3, "c1", 123, "gpt-4o", &mut state3)
        .expect("parse")
        .expect("chunk");
    let u3 = chunk3.usage.expect("usage");
    assert_eq!(
        u3.prompt_tokens_details
            .as_ref()
            .and_then(|d| d.cached_tokens),
        Some(128)
    );
}

#[test]
fn responses_progress_is_metadata_only_and_parts_do_not_close_the_item() {
    let mut s = ResponsesSseState::default();
    for event in ["response.created", "response.in_progress"] {
        let line = format!(r#"data: {{"type":"{event}"}}"#);
        assert!(
            parse_responses_sse_stream_line(&line, "c", 0, "m", &mut s)
                .unwrap()
                .unwrap()
                .is_liveness()
        );
        assert!(!s.reasoning.active);
    }
    for line in [
        r#"data: {"type":"response.output_item.added","item":{"type":"reasoning"}}"#,
        r#"data: {"type":"response.reasoning_summary_part.added"}"#,
        r#"data: {"type":"response.reasoning_text.done","text":"not replayed"}"#,
        r#"data: {"type":"response.reasoning_summary_text.done","text":"not replayed"}"#,
        r#"data: {"type":"response.reasoning_summary_part.done"}"#,
    ] {
        let c = parse_responses_sse_stream_line(line, "c", 0, "m", &mut s)
            .unwrap()
            .unwrap();
        assert!(
            c.is_liveness() && !c.has_content && c.usage.is_none() && c.delta_reasoning.is_none()
        );
        assert!(s.reasoning.active);
    }
    for line in [
        ": ping",
        r#"data: {"type":"ping"}"#,
        r#"data: {"type":"response.unknown"}"#,
    ] {
        assert!(
            parse_responses_sse_stream_line(line, "c", 0, "m", &mut s)
                .unwrap()
                .is_none()
        );
    }
    assert_eq!((s.reasoning.starts, s.reasoning.signals), (1, 5));
    assert!(s.reasoning.first.is_some() && s.reasoning.last >= s.reasoning.first);
    assert!(s.usage.is_none());
}

#[test]
fn responses_reasoning_item_done_keeps_ceiling_active_until_real_output() {
    let mut s = ResponsesSseState::default();
    let start = r#"data: {"type":"response.output_item.added","item":{"type":"reasoning"}}"#;
    let done = r#"data: {"type":"response.output_item.done","item":{"type":"reasoning","encrypted_content":"not replayed"}}"#;
    parse_responses_sse_stream_line(start, "c", 0, "m", &mut s).unwrap();
    let chunk = parse_responses_sse_stream_line(done, "c", 0, "m", &mut s)
        .unwrap()
        .unwrap();
    assert!(chunk.is_liveness());
    assert!(
        s.reasoning.active,
        "must stay protected until output or tool item starts"
    );
    assert_eq!(s.reasoning.ends, 0);
    assert_eq!(s.reasoning.signals, 2);
}

#[test]
fn responses_reasoning_ends_on_non_reasoning_output_or_terminal_event() {
    for end in [
        r#"data: {"type":"response.output_item.added","item":{"type":"function_call","name":"f"}}"#,
        r#"data: {"type":"response.output_item.added","item":{"type":"message"}}"#,
        r#"data: {"type":"response.output_text.delta","delta":"reply"}"#,
        r#"data: {"type":"response.custom_tool_call_input.delta","delta":"{}"}"#,
        r#"data: {"type":"response.completed"}"#,
        "data: [DONE]",
    ] {
        let mut s = ResponsesSseState::default();
        let delta = r#"data: {"type":"response.reasoning_summary_text.delta","delta":"step"}"#;
        parse_responses_sse_stream_line(delta, "c", 0, "m", &mut s).unwrap();
        assert!(s.reasoning.active);
        let _ = parse_responses_sse_stream_line(end, "c", 0, "m", &mut s).unwrap();
        assert!(!s.reasoning.active, "expected finish on {end}");
        assert_eq!(s.reasoning.ends, 1);
        parse_responses_sse_stream_line(delta, "c", 0, "m", &mut s).unwrap();
        assert!(!s.reasoning.active, "late summary");
        parse_responses_sse_stream_line(
            r#"data: {"type":"response.output_item.added","item":{"type":"reasoning"}}"#,
            "c",
            0,
            "m",
            &mut s,
        )
        .unwrap();
        assert_eq!(s.reasoning.starts, 2);
    }
}
