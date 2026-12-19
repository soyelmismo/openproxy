use super::{
    ZdrBytesGuard, ZdrHeadersGuard, ZdrOpenAIResponseGuard, patch_json_request_body_zdr,
    sanitize_upstream_error_kind,
};
use crate::sse::AnthropicToolUseAccumulator;
use crate::streaming_state::{FormatStreamState, StreamingState};
use crate::translation::{openai_response_to_anthropic, openai_response_to_anthropic_ref};
use openproxy_adapters::upstream::UpstreamError;
use openproxy_types::{OpenAIChoice, OpenAIMessage, OpenAIResponse, OpenAIUsage};
use serde_json::json;

fn sample_openai_response(secret: &str) -> OpenAIResponse {
    OpenAIResponse {
        id: "chatcmpl-zdr-test".to_string(),
        object: "chat.completion".to_string(),
        created: 1_700_000_000,
        model: "claude-sonnet-4-5".to_string(),
        choices: vec![OpenAIChoice {
            index: 0,
            message: OpenAIMessage {
                role: "assistant".to_string(),
                content: Some(serde_json::Value::String(secret.to_string())),
                name: None,
                tool_call_id: None,
                tool_calls: None,
                extra: Default::default(),
            },
            finish_reason: Some("stop".to_string()),
        }],
        usage: Some(OpenAIUsage {
            prompt_tokens: 12,
            completion_tokens: 34,
            total_tokens: 46,
            prompt_tokens_details: None,
        }),
    }
}

#[test]
fn zdr_bytes_guard_disarms_on_take_and_drops_cleanly() {
    let raw = bytes::Bytes::from(b"{\"prompt\":\"top-secret-zdr\"}".to_vec());
    let guard = ZdrBytesGuard::new(raw, true);
    assert_eq!(guard.len(), 27);
    let taken = guard.take();
    assert_eq!(taken.as_ref(), b"{\"prompt\":\"top-secret-zdr\"}");

    let guard_drop = ZdrBytesGuard::new(bytes::Bytes::from(b"sensitive-bytes".to_vec()), true);
    drop(guard_drop);
}

#[test]
fn zdr_openai_response_guard_disarms_on_take_and_drops_cleanly() {
    let guard = ZdrOpenAIResponseGuard::new(sample_openai_response("secret-reply"), true);
    let taken = guard.take().expect("response present");
    assert_eq!(
        taken.choices[0].message.content,
        Some(serde_json::Value::String("secret-reply".to_string()))
    );

    let guard_drop = ZdrOpenAIResponseGuard::new(sample_openai_response("ephemeral"), true);
    drop(guard_drop);
}

#[test]
fn zdr_headers_guard_wipes_on_drop() {
    let mut guard = ZdrHeadersGuard::new(
        vec![("authorization".to_string(), "Bearer sk-secret".to_string())],
        true,
    );
    guard.push(("x-custom".to_string(), "value".to_string()));
    assert_eq!(guard.len(), 2);
    drop(guard);
}

#[test]
fn patch_json_request_body_zdr_mutates_and_returns_valid_json() {
    let input = bytes::Bytes::from_static(br#"{"model":"gpt-4","stream":false,"secret":"abc"}"#);
    let out = patch_json_request_body_zdr(input, true, |obj| {
        obj.insert("stream".to_string(), serde_json::Value::Bool(true));
    })
    .expect("valid json patch");
    let parsed: serde_json::Value = serde_json::from_slice(&out).expect("valid output json");
    assert_eq!(parsed["stream"], serde_json::Value::Bool(true));
    assert_eq!(parsed["model"], "gpt-4");
}

#[test]
fn sanitize_upstream_error_kind_never_exposes_raw_payload() {
    let cases = [
        (
            UpstreamError::Connection("secret-host-token".into()),
            "connection",
        ),
        (UpstreamError::Tls("secret-cert-data".into()), "tls"),
        (UpstreamError::Http("secret-upstream-body".into()), "http"),
        (UpstreamError::Decode("secret-prompt-echo".into()), "decode"),
        (UpstreamError::Invalid("secret-url-key".into()), "invalid"),
        (UpstreamError::Cancel, "cancel"),
    ];
    for (err, expected) in cases {
        let kind = sanitize_upstream_error_kind(&err);
        assert_eq!(kind, expected);
        assert!(!kind.contains("secret"));
    }
}

#[test]
fn streaming_state_zeroize_buffers_clears_all_sensitive_fields() {
    let mut state = StreamingState::new_with_zdr(true, true);
    state
        .pre_token_buf
        .push_back(bytes::Bytes::from(b"buffered-token".to_vec()));
    state.gemini_thought_signature = Some("secret-thought-sig".to_string());
    state.upstream_message_id = Some("msg_secret_123".to_string());
    state.current_event_type = Some("content_block_delta".to_string());
    state.tool_use_acc_mut().insert(
        0,
        AnthropicToolUseAccumulator {
            index: 0,
            id: "toolu_123".to_string(),
            name: "read_secret".to_string(),
            arguments: "{\"path\":\"/etc/shadow\"}".to_string(),
        },
    );
    state.format_state = Some(Box::new(FormatStreamState::Responses(
        crate::sse::ResponsesSseState {
            tool_calls: vec![json!({"id": "fc_1", "arguments": "secret-arg"})],
            usage: None,
            usage_presence: openproxy_types::UsagePresence::none(),
            ..Default::default()
        },
    )));

    state.zeroize_buffers();

    assert!(state.pre_token_buf.is_empty());
    assert!(state.gemini_thought_signature.is_none());
    assert!(state.upstream_message_id.is_none());
    assert!(state.current_event_type.is_none());
    assert!(state.tool_use_acc.is_none());
    if let Some(FormatStreamState::Responses(rs)) = state.format_state.as_deref() {
        assert!(rs.tool_calls.is_empty());
    } else {
        panic!("expected Responses format_state");
    }
}

#[test]
fn openai_response_to_anthropic_ref_matches_owned_and_survives_source_zeroize() {
    let mut resp = sample_openai_response("confidential-answer-42");
    let from_ref = openai_response_to_anthropic_ref(&resp);
    let from_owned = openai_response_to_anthropic(resp.clone());

    assert_eq!(from_ref.id, from_owned.id);
    assert_eq!(from_ref.model, from_owned.model);
    assert_eq!(from_ref.content, from_owned.content);
    assert_eq!(from_ref.stop_reason, from_owned.stop_reason);
    assert_eq!(from_ref.usage.input_tokens, from_owned.usage.input_tokens);
    assert_eq!(from_ref.usage.output_tokens, from_owned.usage.output_tokens);

    openproxy_types::zdr::zeroize_openai_response(&mut resp);
    assert!(
        resp.choices
            .first()
            .and_then(|c| c.message.content.as_ref())
            .and_then(serde_json::Value::as_str)
            .is_none_or(str::is_empty)
    );
    assert_eq!(
        from_ref.content[0]["text"],
        serde_json::Value::String("confidential-answer-42".to_string())
    );
}
