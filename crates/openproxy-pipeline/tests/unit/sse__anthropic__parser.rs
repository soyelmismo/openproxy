use super::*;

/// MiniMax streams `data:` lines without an `event:` prefix; the payload's
/// own `type` field must drive dispatch, not the (absent) event line.
#[test]
fn data_only_infers_event_type_from_payload() {
    let mut event: Option<String> = None;
    let out = parse_anthropic_sse_stream_line(
        r#"data: {"type":"message_delta","delta":{"stop_reason":"tool_use"}}"#,
        &mut event,
    )
    .expect("must parse");
    assert_eq!(
        out.as_deref(),
        Some(
            r#"message_delta
{"type":"message_delta","delta":{"stop_reason":"tool_use"}}"#
        )
    );
}

/// Whole-message MiniMax envelope without `type` tag: `content` array +
/// `base_resp` still resolves to a `message` event instead of `unknown`.
#[test]
fn data_only_sniffs_untagged_message_envelope() {
    let mut event: Option<String> = None;
    let out = parse_anthropic_sse_stream_line(
            r#"data: {"base_resp":{"status_code":0},"role":"assistant","content":[{"type":"text","text":"h"}]}"#,
            &mut event,
        )
        .expect("must parse");
    assert!(out.is_some_and(|p| p.starts_with("message\n")));
}

/// An explicit `event:` line always wins over payload inference.
#[test]
fn explicit_event_wins_over_payload_type() {
    let mut event: Option<String> = Some("content_block_delta".to_string());
    let out =
        parse_anthropic_sse_stream_line(r#"data: {"type":"message","content":[]}"#, &mut event)
            .expect("must parse");
    assert!(out.is_some_and(|p| p.starts_with("content_block_delta\n")));
}

/// Unrelated `data:` JSON (no type, no content array) keeps the previous
/// `unknown` behaviour: dropped downstream, never an error.
#[test]
fn data_only_without_type_falls_back_to_unknown() {
    let mut event: Option<String> = None;
    let out =
        parse_anthropic_sse_stream_line(r#"data: {"foo":1}"#, &mut event).expect("must parse");
    assert!(out.is_some_and(|p| p.starts_with("unknown\n")));
}
