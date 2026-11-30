use super::*;
use openproxy_adapters::adapters::devin::protoc;

fn frame_event(payload: &[u8]) -> Vec<u8> {
    wire::wrap_connect_envelope(payload)
}

fn text_frame(text: &str) -> Vec<u8> {
    let mut p = Vec::new();
    protoc::append_string(&mut p, 3, text);
    frame_event(&p)
}

fn tool_call_frame(id: &str, name: &str, args: &str) -> Vec<u8> {
    tool_delta_frame(id, name, args, "")
}

/// One field-6 tool-call delta with optional fields skipped when empty —
/// continuation deltas on the wire carry only `arguments`.
fn tool_delta_frame(id: &str, name: &str, args: &str, invalid_json: &str) -> Vec<u8> {
    let mut tc = Vec::new();
    if !id.is_empty() {
        protoc::append_string(&mut tc, 1, id);
    }
    if !name.is_empty() {
        protoc::append_string(&mut tc, 2, name);
    }
    if !args.is_empty() {
        protoc::append_string(&mut tc, 3, args);
    }
    if !invalid_json.is_empty() {
        protoc::append_string(&mut tc, 4, invalid_json);
    }
    let mut p = Vec::new();
    protoc::append_message(&mut p, 6, &tc);
    frame_event(&p)
}

fn usage_frame(prompt: u64, completion: u64) -> Vec<u8> {
    let mut u = Vec::new();
    protoc::append_varint_field(&mut u, 2, prompt);
    protoc::append_varint_field(&mut u, 3, completion);
    let mut p = Vec::new();
    protoc::append_message(&mut p, 7, &u);
    frame_event(&p)
}

fn stop_frame(reason: u64) -> Vec<u8> {
    let mut p = Vec::new();
    protoc::append_varint_field(&mut p, 5, reason);
    frame_event(&p)
}

fn eos_trailer(payload: &[u8]) -> Vec<u8> {
    let mut out = vec![0x02];
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    out
}

fn base_frame() -> wire::DevinFrame {
    wire::DevinFrame::default()
}

#[test]
fn chunk_maps_text_thinking_and_usage() {
    let mut state = DevinStreamState::default();
    let frame = wire::DevinFrame {
        text: "hello".into(),
        thinking_text: "hmm".into(),
        usage: Some(wire::DevinUsage {
            prompt_tokens: 10,
            completion_tokens: 4,
            cached_tokens: 3,
            ..Default::default()
        }),
        ..base_frame()
    };
    let chunk = devin_frame_to_chunk(&mut state, &frame, "id1", 7, "m").unwrap();
    assert!(chunk.has_content);
    assert_eq!(chunk.delta_reasoning.as_deref(), Some("hmm"));
    let delta = &chunk.payload["choices"][0]["delta"];
    assert_eq!(delta["content"], "hello");
    assert_eq!(delta["reasoning_content"], "hmm");
    let usage = chunk.usage.unwrap();
    assert_eq!(usage.prompt_tokens, 13); // prompt + cached merged
    assert_eq!(usage.completion_tokens, 4);
    assert_eq!(
        usage.prompt_tokens_details.and_then(|d| d.cached_tokens),
        Some(3)
    );
}

#[test]
fn chunk_metadata_only_frame_is_skipped() {
    let mut state = DevinStreamState::default();
    let frame = wire::DevinFrame {
        timestamp_secs: 123,
        ..base_frame()
    };
    assert!(devin_frame_to_chunk(&mut state, &frame, "id", 0, "m").is_none());
}

#[test]
fn chunk_tool_calls_get_stable_indices_and_encoded_ids() {
    let mut state = DevinStreamState::default();
    let frame = wire::DevinFrame {
        tool_call_deltas: vec![
            wire::DevinToolCallDelta {
                id: "call_1".into(),
                name: "exec".into(),
                arguments: "{\"a\":".into(),
                ..Default::default()
            },
            wire::DevinToolCallDelta {
                id: "call_2".into(),
                name: "read".into(),
                arguments: "{}".into(),
                ..Default::default()
            },
        ],
        ..base_frame()
    };
    let chunk = devin_frame_to_chunk(&mut state, &frame, "id", 0, "m").unwrap();
    let calls = chunk.payload["choices"][0]["delta"]["tool_calls"]
        .as_array()
        .unwrap();
    assert_eq!(calls[0]["index"], 0);
    assert_eq!(calls[1]["index"], 1);
    assert_eq!(calls[0]["id"], "call_1");
    assert_eq!(calls[0]["function"]["name"], "exec");
    assert_eq!(calls[0]["type"], "function");

    // Second delta for call_1 reuses index 0 and omits id/type.
    let frame2 = wire::DevinFrame {
        tool_call_deltas: vec![wire::DevinToolCallDelta {
            id: "call_1".into(),
            arguments: "1}".into(),
            ..Default::default()
        }],
        ..base_frame()
    };
    let chunk2 = devin_frame_to_chunk(&mut state, &frame2, "id", 0, "m").unwrap();
    let calls2 = chunk2.payload["choices"][0]["delta"]["tool_calls"]
        .as_array()
        .unwrap();
    assert_eq!(calls2[0]["index"], 0);
    assert!(calls2[0].get("id").is_none());
    assert_eq!(calls2[0]["function"]["arguments"], "1}");
}

#[test]
fn chunk_tool_call_id_gets_encoded_when_not_portable() {
    let mut state = DevinStreamState::default();
    let frame = wire::DevinFrame {
        tool_call_deltas: vec![wire::DevinToolCallDelta {
            id: "weird id with spaces!!".into(),
            name: "f".into(),
            arguments: "{}".into(),
            ..Default::default()
        }],
        ..base_frame()
    };
    let chunk = devin_frame_to_chunk(&mut state, &frame, "id", 0, "m").unwrap();
    let id = chunk.payload["choices"][0]["delta"]["tool_calls"][0]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(id.starts_with("cpa_tid_v1_"));
    // Round-trip: the request-side restore decodes it back.
    assert_eq!(
        wire::decode_devin_tool_call_id(&id),
        "weird id with spaces!!"
    );
}

#[test]
fn done_chunk_finish_reason_mapping() {
    let mut state = DevinStreamState::default();
    // No stop reason, no tools → stop.
    let c = devin_done_chunk(&state, "id", 0, "m");
    assert_eq!(c.payload["choices"][0]["finish_reason"], "stop");
    assert!(c.done);

    // Stop reason 3 (MAX_TOKENS) → length.
    state.last_stop_reason = 3;
    let c = devin_done_chunk(&state, "id", 0, "m");
    assert_eq!(c.payload["choices"][0]["finish_reason"], "length");

    // Stop reason 11 → content_filter.
    state.last_stop_reason = 11;
    let c = devin_done_chunk(&state, "id", 0, "m");
    assert_eq!(c.payload["choices"][0]["finish_reason"], "content_filter");

    // Tool calls with generic stop → tool_calls.
    state.last_stop_reason = 0;
    state.saw_tool_calls = true;
    let c = devin_done_chunk(&state, "id", 0, "m");
    assert_eq!(c.payload["choices"][0]["finish_reason"], "tool_calls");
}

#[test]
fn unary_fold_text_tools_usage_and_finish() {
    let mut body = Vec::new();
    body.extend_from_slice(&text_frame("partial "));
    body.extend_from_slice(&tool_call_frame("call_9", "exec", "{\"cmd\":\"ls\"}"));
    body.extend_from_slice(&text_frame("done"));
    body.extend_from_slice(&usage_frame(10, 5));
    body.extend_from_slice(&stop_frame(0));
    body.extend_from_slice(&eos_trailer(b"{}"));

    let resp = fold_devin_body_to_openai_response(&body, "devin-model").unwrap();
    assert_eq!(resp.model, "devin-model");
    let choice = &resp.choices[0];
    assert_eq!(choice.message.content, Some(json!("partial done")));
    let calls = choice.message.tool_calls.as_ref().unwrap();
    assert_eq!(calls[0]["function"]["name"], "exec");
    assert_eq!(calls[0]["function"]["arguments"], "{\"cmd\":\"ls\"}");
    assert_eq!(choice.finish_reason.as_deref(), Some("tool_calls"));
    let usage = resp.usage.unwrap();
    assert_eq!(usage.prompt_tokens, 10);
    assert_eq!(usage.completion_tokens, 5);
}

#[test]
fn unary_fold_thinking_lands_in_reasoning_content() {
    let mut p = Vec::new();
    protoc::append_string(&mut p, 9, "reasoning ");
    protoc::append_string(&mut p, 9, "chunk2");
    let mut body = frame_event(&p);
    body.extend_from_slice(&eos_trailer(b"{}"));

    let resp = fold_devin_body_to_openai_response(&body, "m").unwrap();
    assert_eq!(
        resp.choices[0].message.extra["reasoning_content"],
        json!("reasoning chunk2")
    );
}

#[test]
fn unary_fold_trailer_error_becomes_upstream_error() {
    let mut body = text_frame("x");
    body.extend_from_slice(&eos_trailer(
        br#"{"error":{"code":"resource_exhausted","message":"quota exceeded"}}"#,
    ));
    let err = fold_devin_body_to_openai_response(&body, "m").unwrap_err();
    match err {
        CoreError::UpstreamError { status, .. } => assert_eq!(status, 429),
        other => panic!("expected UpstreamError, got {other:?}"),
    }
}

#[test]
fn unary_fold_truncated_body_errors() {
    let mut body = text_frame("abc");
    body.truncate(body.len() - 2);
    let err = fold_devin_body_to_openai_response(&body, "m").unwrap_err();
    assert!(matches!(err, CoreError::UpstreamConnection(_)));
}

// Regression: upstream sends call metadata (id/name) on the first delta
// and bare argument fragments on id-less continuation deltas. Those must
// merge into one call instead of spawning a phantom id-less call.
#[test]
fn unary_fold_idless_deltas_continue_active_call() {
    let mut body = Vec::new();
    body.extend_from_slice(&tool_delta_frame("toolu_1", "terminal", "", ""));
    body.extend_from_slice(&tool_delta_frame("", "", "{\"command\":\"", ""));
    body.extend_from_slice(&tool_delta_frame("", "", "ls\"}", ""));
    body.extend_from_slice(&eos_trailer(b"{}"));

    let resp = fold_devin_body_to_openai_response(&body, "m").unwrap();
    let calls = resp.choices[0].message.tool_calls.as_ref().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["id"], "toolu_1");
    assert_eq!(calls[0]["function"]["name"], "terminal");
    assert_eq!(calls[0]["function"]["arguments"], "{\"command\":\"ls\"}");
}

#[test]
fn unary_fold_idless_delta_goes_to_last_touched_call() {
    let mut body = Vec::new();
    body.extend_from_slice(&tool_delta_frame("a", "exec", "{\"a\":1}", ""));
    body.extend_from_slice(&tool_delta_frame("b", "read", "", ""));
    // Id-less fragment continues call "b", not "a".
    body.extend_from_slice(&tool_delta_frame("", "", "{\"p\":2}", ""));
    body.extend_from_slice(&eos_trailer(b"{}"));

    let resp = fold_devin_body_to_openai_response(&body, "m").unwrap();
    let calls = resp.choices[0].message.tool_calls.as_ref().unwrap();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0]["function"]["arguments"], "{\"a\":1}");
    assert_eq!(calls[1]["id"], "b");
    assert_eq!(calls[1]["function"]["arguments"], "{\"p\":2}");
}

// Regression: when upstream cannot parse arguments it ships the raw
// payload on `invalid_json_str`; it must surface as the call arguments.
#[test]
fn unary_fold_invalid_json_str_fills_arguments() {
    let mut body = Vec::new();
    body.extend_from_slice(&tool_delta_frame("t", "apply_patch", "", "*** begin"));
    body.extend_from_slice(&tool_delta_frame("", "", "", " patch ***"));
    body.extend_from_slice(&eos_trailer(b"{}"));

    let resp = fold_devin_body_to_openai_response(&body, "m").unwrap();
    let calls = resp.choices[0].message.tool_calls.as_ref().unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["function"]["arguments"], "*** begin patch ***");
}

#[test]
fn chunk_idless_delta_continues_active_index() {
    let mut state = DevinStreamState::default();
    let open = wire::DevinFrame {
        tool_call_deltas: vec![wire::DevinToolCallDelta {
            id: "toolu_9".into(),
            name: "terminal".into(),
            ..Default::default()
        }],
        ..base_frame()
    };
    let cont = wire::DevinFrame {
        tool_call_deltas: vec![wire::DevinToolCallDelta {
            arguments: "{\"command\":\"ls\"}".into(),
            ..Default::default()
        }],
        ..base_frame()
    };
    devin_frame_to_chunk(&mut state, &open, "id", 0, "m");
    let chunk = devin_frame_to_chunk(&mut state, &cont, "id", 0, "m").unwrap();
    let calls = chunk.payload["choices"][0]["delta"]["tool_calls"]
        .as_array()
        .unwrap();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["index"], 0);
    assert_eq!(calls[0]["function"]["arguments"], "{\"command\":\"ls\"}");
}

#[test]
fn devin_tool_index_caps_at_max_tool_calls() {
    let mut state = DevinStreamState::default();
    for i in 0..(MAX_TOOL_CALLS + 32) {
        let res = devin_tool_index(&mut state, &format!("toolu_{i}"));
        if i < MAX_TOOL_CALLS {
            assert_eq!(res, Some((i as u32, true)));
        } else {
            assert_eq!(res, None);
        }
    }
    assert_eq!(state.tool_index_by_id.len(), MAX_TOOL_CALLS);
    assert_eq!(devin_tool_index(&mut state, "toolu_0"), Some((0, false)));
}
