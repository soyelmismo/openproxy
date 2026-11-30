use super::*;

fn translate(event: &str, data: &str) -> Result<Option<UpstreamSseChunk>> {
    let payload = format!("{event}\n{data}");
    translate_anthropic_sse_event(
        &payload,
        "chatcmpl-1",
        1_700_000_000,
        "claude-opus-5-5",
        &mut std::collections::HashMap::new(),
        &mut 0,
    )
}

/// Translate an event that must parse, and unwrap its payload.
fn translate_ok(event: &str, data: &str) -> Option<UpstreamSseChunk> {
    translate(event, data).expect("translation must not fail on a well-formed event")
}

/// The vendor reports reasoning it withholds from the stream: empty
/// `thinking` plus `estimated_tokens`. Must produce liveness, not
/// `None`, or the TTFT gate keeps counting and the request dies before
/// the first visible token.
#[test]
fn empty_thinking_with_estimated_tokens_is_liveness() {
    let chunk = translate_ok(
        "content_block_delta",
        r#"{"index":0,"delta":{"type":"thinking_delta","thinking":"","estimated_tokens":120}}"#,
    )
    .expect("hidden progress must yield a liveness chunk");
    assert!(chunk.is_liveness());
    assert!(!chunk.has_content);
    assert!(!chunk.done);
    assert!(chunk.usage.is_none());
    assert!(chunk.delta_reasoning.is_none());
}

/// Empty `thinking` with no estimate carries no progress information, so
/// there is nothing to report and the event stays dropped.
#[test]
fn empty_thinking_without_estimated_tokens_is_dropped() {
    assert!(
        translate_ok(
            "content_block_delta",
            r#"{"index":0,"delta":{"type":"thinking_delta","thinking":""}}"#,
        )
        .is_none()
    );
    assert!(
        translate_ok(
            "content_block_delta",
            r#"{"index":0,"delta":{"type":"thinking_delta"}}"#
        )
        .is_none()
    );
}

/// A zero estimate claims no tokens were generated, so it is not a
/// progress signal and the event stays dropped.
#[test]
fn zero_estimated_tokens_is_not_progress() {
    assert!(
        translate_ok(
            "content_block_delta",
            r#"{"index":0,"delta":{"type":"thinking_delta","thinking":"","estimated_tokens":0}}"#,
        )
        .is_none()
    );
}

/// A non-numeric estimate makes the event unparseable, which the caller
/// already treats as non-progress (a logged parse warning).
#[test]
fn negative_estimates_are_not_progress() {
    assert!(
        translate_ok(
            "content_block_delta",
            r#"{"index":0,"delta":{"type":"thinking_delta","thinking":"","estimated_tokens":-5}}"#,
        )
        .is_none()
    );
    let parsed = translate(
        "content_block_delta",
        r#"{"index":0,"delta":{"type":"thinking_delta","thinking":"","estimated_tokens":"not-a-number"}}"#,
    );
    assert!(parsed.is_err());
}

/// Real reasoning text keeps its existing behaviour: forwarded as a
/// reasoning delta with content.
#[test]
fn thinking_with_text_is_still_forwarded() {
    let chunk = translate_ok(
        "content_block_delta",
        r#"{"index":0,"delta":{"type":"thinking_delta","thinking":"weighing options","estimated_tokens":120}}"#,
    )
    .expect("visible reasoning must still be forwarded");
    assert!(!chunk.is_liveness());
    assert!(chunk.has_content);
    assert_eq!(chunk.delta_reasoning.as_deref(), Some("weighing options"));
}

/// `estimated_tokens` on a *text* delta is not a progress signal: only
/// the thinking branch interprets it.
#[test]
fn estimated_tokens_on_text_delta_is_not_progress() {
    assert!(
        translate_ok(
            "content_block_delta",
            r#"{"index":0,"delta":{"type":"text_delta","text":"","estimated_tokens":120}}"#,
        )
        .is_none()
    );
}

/// `input_json_delta` with an empty fragment keeps dropping, exactly as
/// before: tool arguments are content when they arrive, never progress.
#[test]
fn empty_tool_arguments_are_not_progress() {
    assert!(
        translate_ok(
            "content_block_delta",
            r#"{"index":0,"delta":{"type":"input_json_delta","partial_json":""}}"#,
        )
        .is_none()
    );
}

/// The liveness chunk is recognised only by the documented shape, so a
/// final chunk with a `Null` payload is never mistaken for progress.
#[test]
fn done_chunk_is_not_liveness() {
    let done = UpstreamSseChunk::done();
    assert!(done.done);
    assert!(!done.is_liveness());
}

/// MiniMax ships `tool_use` blocks with the full `input` object inline in
/// `content_block_start` instead of streaming `input_json_delta`
/// fragments. The accumulator must be seeded so the final arguments are
/// not silently empty.
#[test]
fn tool_use_with_inline_input_seeds_arguments() {
    let mut acc: std::collections::HashMap<u32, AnthropicToolUseAccumulator> =
        std::collections::HashMap::new();
    let mut counter = 0u32;
    let payload = format!(
        "{}\n{}",
        "content_block_start",
        r#"{"index":0,"content_block":{"type":"tool_use","id":"call_x","name":"execute_code","input":{"code":"print(1)"}}}"#
    );
    let chunk = translate_anthropic_sse_event(
        &payload,
        "chatcmpl-1",
        1_700_000_000,
        "m",
        &mut acc,
        &mut counter,
    )
    .expect("content_block_start must translate")
    .expect("tool_use start must emit a chunk");
    assert!(!chunk.done);
    let acc = acc
        .values()
        .next()
        .expect("tool_use accumulator must be created");
    assert_eq!(acc.arguments, r#"{"code":"print(1)"}"#);
}

/// Spec-compliant `content_block_start` carries `input: {}` — that must
/// NOT seed garbage into the accumulator; later `input_json_delta`
/// fragments own the arguments string.
#[test]
fn tool_use_with_empty_inline_input_stays_empty() {
    let mut acc: std::collections::HashMap<u32, AnthropicToolUseAccumulator> =
        std::collections::HashMap::new();
    let mut counter = 0u32;
    let payload = format!(
        "{}\n{}",
        "content_block_start",
        r#"{"index":0,"content_block":{"type":"tool_use","id":"call_y","name":"read","input":{}}}"#
    );
    translate_anthropic_sse_event(
        &payload,
        "chatcmpl-1",
        1_700_000_000,
        "m",
        &mut acc,
        &mut counter,
    )
    .expect("content_block_start must translate");
    let acc = acc
        .values()
        .next()
        .expect("tool_use accumulator must be created");
    assert!(acc.arguments.is_empty());
}

/// A whole-message `data:` event (MiniMax unary-in-stream shape: `type:
/// message` plus `base_resp`) must translate into ONE terminal chunk that
/// carries the assistant delta, tool_calls, finish_reason and usage —
/// never a silent `Ok(None)` drop.
#[test]
fn whole_message_event_produces_done_chunk() {
    let mut acc: std::collections::HashMap<u32, AnthropicToolUseAccumulator> =
        std::collections::HashMap::new();
    let mut counter = 0u32;
    let payload = format!(
        "{}\n{}",
        "message",
        r#"{"type":"message","base_resp":{"status_code":0,"status_msg":""},"role":"assistant","model":"MiniMax-M3.1-Flash","stop_reason":"tool_use","content":[{"type":"thinking","thinking":"hmm"},{"type":"tool_use","id":"toolu_1","name":"execute_code","input":{"code":"x=1"}}],"usage":{"input_tokens":10,"output_tokens":5}}"#
    );
    let chunk = translate_anthropic_sse_event(
        &payload,
        "chatcmpl-1",
        1_700_000_000,
        "m",
        &mut acc,
        &mut counter,
    )
    .expect("message event must translate")
    .expect("message event must emit a chunk");
    assert!(chunk.done);
    let choice = &chunk.payload["choices"][0];
    assert_eq!(choice["finish_reason"], "tool_calls");
    let tc = &choice["delta"]["tool_calls"][0];
    assert_eq!(tc["function"]["name"], "execute_code");
    assert_eq!(tc["function"]["arguments"], r#"{"code":"x=1"}"#);
    assert_eq!(chunk.usage.as_ref().map(|u| u.completion_tokens), Some(5));
    assert_eq!(chunk.stop_reason.as_deref(), Some("tool_use"));
    assert_eq!(chunk.delta_reasoning.as_deref(), Some("hmm"));
}

/// The MiniMax envelope sometimes omits the `type` tag entirely (only
/// `base_resp` + `content`). The message branch must still translate it.
#[test]
fn whole_message_without_type_tag_produces_done_chunk() {
    let mut acc: std::collections::HashMap<u32, AnthropicToolUseAccumulator> =
        std::collections::HashMap::new();
    let mut counter = 0u32;
    let payload = format!(
        "{}\n{}",
        "message",
        r#"{"base_resp":{"status_code":0},"role":"assistant","content":[{"type":"text","text":"hola"}],"stop_reason":"end_turn","usage":{"input_tokens":3,"output_tokens":2}}"#
    );
    let chunk = translate_anthropic_sse_event(
        &payload,
        "chatcmpl-1",
        1_700_000_000,
        "m",
        &mut acc,
        &mut counter,
    )
    .expect("message event must translate")
    .expect("message event must emit a chunk");
    assert!(chunk.done);
    let choice = &chunk.payload["choices"][0];
    assert_eq!(choice["delta"]["content"], "hola");
}

/// An `error`-typed SSE event must surface a failure instead of becoming
/// a silently dropped `Ok(None)`.
#[test]
fn error_event_surfaces_failure() {
    let mut acc: std::collections::HashMap<u32, AnthropicToolUseAccumulator> =
        std::collections::HashMap::new();
    let mut counter = 0u32;
    let payload = format!(
        "{}\n{}",
        "error", r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#
    );
    let res = translate_anthropic_sse_event(
        &payload,
        "chatcmpl-1",
        1_700_000_000,
        "m",
        &mut acc,
        &mut counter,
    );
    assert!(res.is_err());
}
