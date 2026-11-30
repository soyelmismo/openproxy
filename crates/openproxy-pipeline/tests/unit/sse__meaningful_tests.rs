use super::*;
use crate::sse::parse_inline_sse_error;
use openproxy_types::TargetFormat;

#[test]
fn rejects_non_token_frames_fail_closed() {
    let non_tokens: &[&[u8]] = &[
        b": keep-alive\n\n",
        b"   \n\n",
        b"data: [DONE]\n\n",
        b"data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"\"},\"finish_reason\":null}]}\n\n",
        b"data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"\"}]}\n\n",
        b"data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"error\"}]}\n\n",
        b"data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{}]},\"finish_reason\":null}]}\n\n",
        b"data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"\"}}]},\"finish_reason\":null}]}\n\n",
        b"data: {\"choices\":[{\"index\":0,\"delta\":{\"function_call\":{}},\"finish_reason\":null}]}\n\n",
        b"data: {\"choices\":[{\"index\":0,\"delta\":{\"audio\":{}},\"finish_reason\":null}]}\n\n",
        b"data: {\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":0}}\n\n",
        b"data: {\"choices\":null,\"usage\":{\"prompt_tokens\":10}}\n\n",
        b"data: {\"choices\":null,\"error\":{\"message\":\"overloaded\",\"code\":503}}\n\n",
        b"data: {\"error\":{\"message\":\"rate limited\"}}\n\n",
        b"event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\"}}\n\n",
        b"event: ping\ndata: {\"type\":\"ping\"}\n\n",
        b"event: content_block_start\ndata: {\"type\":\"content_block_start\",\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        b"event: error\ndata: {\"type\":\"error\",\"error\":{\"message\":\"overloaded\"}}\n\n",
        b"data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_1\"}}\n\n",
        b"data: {\"type\":\"response.in_progress\",\"response\":{\"id\":\"resp_1\"}}\n\n",
        b"data: {\"type\":\"response.failed\",\"response\":{\"id\":\"resp_1\"}}\n\n",
        b"data: not valid json at all\n\n",
        b"data: {\"choices\":[{\"delta\":\ndata: {\"content\":\"\"}}]}\n\n",
    ];
    for frame in non_tokens {
        assert!(
            !sse_chunk_has_meaningful_token_for_format(frame, TargetFormat::Openai),
            "expected non-token for: {}",
            String::from_utf8_lossy(frame)
        );
    }
    assert!(sse_chunk_is_comment_only(b": keep-alive\n\n"));
    assert!(!sse_chunk_is_comment_only(b"data: [DONE]\n\n"));
}

#[test]
fn accepts_meaningful_tokens_across_protocols() {
    let tokens: &[&[u8]] = &[
        b"data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\" \"},\"finish_reason\":null}]}\n\n",
        b"data:{\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"},\"finish_reason\":null}]}\n\n",
        b"data: {\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"step\"},\"finish_reason\":null}]}\n\n",
        b"data: {\"choices\":[{\"index\":0,\"delta\":{\"reasoning\":\"step\"},\"finish_reason\":null}]}\n\n",
        b"data: {\"choices\":[{\"index\":0,\"delta\":{\"refusal\":\"cannot\"},\"finish_reason\":null}]}\n\n",
        b"data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\"}]},\"finish_reason\":null}]}\n\n",
        b"data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"name\":\"search\"}}]},\"finish_reason\":null}]}\n\n",
        b"data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"{\"}}]},\"finish_reason\":null}]}\n\n",
        b"data: {\"choices\":[{\"index\":0,\"delta\":{\"function_call\":{\"name\":\"fn\"}},\"finish_reason\":null}]}\n\n",
        b"data: {\"choices\":[{\"index\":0,\"delta\":{\"audio\":{\"transcript\":\"hi\"}},\"finish_reason\":null}]}\n\n",
        b"data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        b"data: {\"choices\":[{\"delta\":\ndata: {\"content\":\"multiline\"}}]}\n\n",
        b"event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}\n\n",
        b"event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"hmm\"}}\n\n",
        b"event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\"}}\n\n",
        b"event: content_block_start\ndata: {\"type\":\"content_block_start\",\"content_block\":{\"type\":\"tool_use\",\"name\":\"bash\"}}\n\n",
        b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"hi\"}\n\n",
        b"data: {\"type\":\"response.refusal.delta\",\"delta\":\"cannot\"}\n\n",
        b"data: {\"type\":\"response.reasoning_summary_text.delta\",\"delta\":\"step\"}\n\n",
        b"data: {\"type\":\"response.function_call_arguments.delta\",\"delta\":\"{\"}\n\n",
        b"data: {\"type\":\"response.output_item.added\",\"item\":{\"type\":\"function_call\",\"name\":\"get_weather\"}}\n\n",
    ];
    for frame in tokens {
        assert!(
            sse_chunk_has_meaningful_token_for_format(frame, TargetFormat::Openai),
            "expected meaningful token for: {}",
            String::from_utf8_lossy(frame)
        );
    }
}

#[test]
fn format_aware_filters_untranslated_openai_delta_fields() {
    let openai_reasoning =
        b"data: {\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"think\"},\"finish_reason\":null}]}\n\n";
    let openai_reasoning_alt =
        b"data: {\"choices\":[{\"index\":0,\"delta\":{\"reasoning\":\"think\"},\"finish_reason\":null}]}\n\n";
    let openai_refusal =
        b"data: {\"choices\":[{\"index\":0,\"delta\":{\"refusal\":\"no\"},\"finish_reason\":null}]}\n\n";

    // Anthropic ignores reasoning_content, reasoning, refusal, function_call, audio.
    assert!(!sse_chunk_has_meaningful_token_for_format(
        openai_reasoning,
        TargetFormat::Anthropic
    ));
    assert!(!sse_chunk_has_meaningful_token_for_format(
        openai_refusal,
        TargetFormat::Anthropic
    ));
    // Responses forwards reasoning_content, but ignores reasoning and refusal on OpenAI chat deltas.
    assert!(sse_chunk_has_meaningful_token_for_format(
        openai_reasoning,
        TargetFormat::Responses
    ));
    assert!(!sse_chunk_has_meaningful_token_for_format(
        openai_reasoning_alt,
        TargetFormat::Responses
    ));
    assert!(!sse_chunk_has_meaningful_token_for_format(
        openai_refusal,
        TargetFormat::Responses
    ));
    let anthropic_thinking =
        b"data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"thinking_delta\",\"thinking\":\"think\"}}\n\n";
    assert!(sse_chunk_has_meaningful_token_for_format(
        anthropic_thinking,
        TargetFormat::Anthropic
    ));
}

#[test]
fn inline_sse_error_catches_null_spaced_choices_and_json_escapes() {
    let err_null = parse_inline_sse_error(
        r#"{"choices": null, "error": {"message": "overloaded", "code": 503}}"#,
    )
    .expect("must detect inline error with choices: null");
    assert_eq!(err_null.status_code, 503);

    let err_spaced = parse_inline_sse_error(
        r#"{"choices": [], "error": {"message": "rate limited", "code": 429}}"#,
    )
    .expect("must detect inline error with choices: []");
    assert_eq!(err_spaced.status_code, 429);

    let err_escaped = parse_inline_sse_error(
        r#"{"choices": null, "error": {"message": "invalid \"model\"\nretry", "code": 400}}"#,
    )
    .expect("must detect inline error with JSON escape sequences");
    assert_eq!(err_escaped.status_code, 400);
    assert_eq!(err_escaped.message.as_ref(), "invalid \"model\"\nretry");
}
