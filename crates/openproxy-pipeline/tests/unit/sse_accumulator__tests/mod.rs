use super::*;
use crate::translation::OpenAIUsage;
use openproxy_types::message::PromptTokensDetails;
use serde_json::Value;

#[test]
fn empty_accumulator_produces_minimal_response() {
    let acc = ResponseAccumulator::new();
    let v = acc.finish("chatcmpl-test", 1234, "test-model");
    assert_eq!(v["id"], "chatcmpl-test");
    assert_eq!(v["model"], "test-model");
    assert_eq!(v["choices"][0]["message"]["role"], "assistant");
    assert_eq!(v["choices"][0]["message"]["content"], Value::Null);
    assert_eq!(v["choices"][0]["finish_reason"], Value::Null);
    assert!(v.get("usage").is_none());
}

#[test]
fn openai_raw_payloads_concatenate_content() {
    let mut acc = ResponseAccumulator::new();
    acc.append_openai_raw(r#"{"choices":[{"delta":{"content":"hi"}}]}"#);
    acc.append_openai_raw(r#"{"choices":[{"delta":{"content":" there"}}]}"#);
    assert_eq!(
        acc.finish("id", 0, "m")["choices"][0]["message"]["content"],
        "hi there"
    );
}

#[test]
fn openai_raw_payloads_multibyte_utf8_boundaries() {
    let mut acc = ResponseAccumulator::new();
    acc.append_openai_raw(r#"{"choices":[{"delta":{"content":"при"}}]}"#);
    acc.append_openai_raw(r#"{"choices":[{"delta":{"content":"вет"}}]}"#);
    assert_eq!(
        acc.finish("id", 0, "m")["choices"][0]["message"]["content"],
        "привет"
    );
}

#[test]
fn openai_raw_payloads_mid_stream_malformed_json() {
    let mut acc = ResponseAccumulator::new();
    acc.append_openai_raw(r#"{"choices":[{"delta":{"content":"good"}}]}"#);
    acc.append_openai_raw(r#"{"choices":[{"delta":{"content":" malformed"#);
    acc.append_openai_raw(r#"{"choices":[{"delta":{"content":" bye"}}]}"#);
    assert_eq!(
        acc.finish("id", 0, "m")["choices"][0]["message"]["content"],
        "good bye"
    );
}

#[test]
fn reasoning_goes_into_extra() {
    let mut acc = ResponseAccumulator::new();
    acc.append_reasoning("step 1");
    acc.append_reasoning(" + step 2");
    let v = acc.finish("id", 0, "m");
    assert_eq!(
        v["choices"][0]["message"]["reasoning_content"],
        "step 1 + step 2"
    );
}

#[test]
fn anthropic_tool_use_lifecycle() {
    let mut acc = ResponseAccumulator::new();
    acc.update_anthropic_tool_use(AnthropicToolEvent::Open(Box::new(AnthropicToolOpen {
        id: "toolu_1".into(),
        name: "get_weather".into(),
    })));
    acc.update_anthropic_tool_use(AnthropicToolEvent::Delta {
        partial_json: r#"{"city":"#.into(),
    });
    acc.update_anthropic_tool_use(AnthropicToolEvent::Delta {
        partial_json: r#""Madrid"}"#.into(),
    });
    acc.update_anthropic_tool_use(AnthropicToolEvent::Close);
    let v = acc.finish("id", 0, "m");
    let tc = &v["choices"][0]["message"]["tool_calls"].as_array().unwrap()[0];
    assert_eq!(tc["id"], "toolu_1");
    assert_eq!(tc["function"]["name"], "get_weather");
    assert_eq!(tc["function"]["arguments"], r#"{"city":"Madrid"}"#);
}

#[test]
fn cap_truncates_and_sets_flag() {
    let mut acc = ResponseAccumulator::new();
    let big = "x".repeat(MAX_ACCUMULATED_BYTES);
    acc.append_openai_raw(&format!(
        r#"{{"choices":[{{"delta":{{"content":"{big}"}}}}]}}"#
    ));
    assert!(!acc.is_truncated());
    acc.append_openai_raw(r#"{"choices":[{"delta":{"content":"more"}}]}"#);
    assert!(acc.is_truncated());
    assert_eq!(
        acc.finish("id", 0, "m")["choices"][0]["message"]["truncated"],
        Value::Bool(true)
    );
}

#[test]
fn test_256k_cap_exact_boundary() {
    assert_eq!(MAX_ACCUMULATED_BYTES, 262_144);
    let mut acc = ResponseAccumulator::new();
    let exact_bytes = "a".repeat(262_144);
    acc.append_openai_raw(&format!(
        r#"{{"choices":[{{"delta":{{"content":"{exact_bytes}"}}}}]}}"#
    ));
    assert!(!acc.is_truncated());
    acc.append_openai_raw(r#"{"choices":[{"delta":{"content":"b"}}]}"#);
    assert!(acc.is_truncated());
}

#[test]
fn usage_and_stop_reason_populated() {
    let mut acc = ResponseAccumulator::new();
    acc.set_usage(OpenAIUsage {
        prompt_tokens: 10,
        completion_tokens: 20,
        total_tokens: 30,
        prompt_tokens_details: None,
    });
    acc.set_stop_reason("stop");
    let v = acc.finish("id", 0, "m");
    assert_eq!(v["usage"]["total_tokens"], 30);
    assert_eq!(v["choices"][0]["finish_reason"], "stop");
}

/// The accumulator must carry per-field presence so the final fold can tell
/// an explicit upstream zero from a field that never arrived.
#[test]
fn set_usage_with_presence_merges_per_field_flags() {
    use openproxy_types::UsagePresence;

    let mut acc = ResponseAccumulator::new();
    assert_eq!(acc.usage_presence(), UsagePresence::none());

    acc.set_usage_with_presence(
        OpenAIUsage {
            prompt_tokens: 17,
            completion_tokens: 0,
            total_tokens: 17,
            prompt_tokens_details: None,
        },
        UsagePresence {
            prompt: true,
            completion: false,
            total: true,
            cached: false,
        },
    );
    assert_eq!(
        acc.usage_presence(),
        UsagePresence {
            prompt: true,
            completion: false,
            total: true,
            cached: false,
        }
    );

    // A later frame that does carry `completion_tokens: 0` must add the flag
    // without clearing the ones already observed.
    acc.set_usage_with_presence(
        OpenAIUsage {
            prompt_tokens: 17,
            completion_tokens: 0,
            total_tokens: 17,
            prompt_tokens_details: None,
        },
        UsagePresence {
            prompt: true,
            completion: true,
            total: true,
            cached: false,
        },
    );
    assert_eq!(
        acc.usage_presence(),
        UsagePresence {
            prompt: true,
            completion: true,
            total: true,
            cached: false,
        }
    );
}

/// Gemini reports `cachedContentTokenCount` on some `usageMetadata` chunks
/// and not on others. A later sparser chunk must not wipe the cache counter.
#[test]
fn set_usage_preserves_cached_tokens_from_earlier_chunk() {
    let mut acc = ResponseAccumulator::new();
    acc.set_usage(OpenAIUsage {
        prompt_tokens: 10000,
        completion_tokens: 2,
        total_tokens: 10002,
        prompt_tokens_details: Some(PromptTokensDetails {
            cached_tokens: Some(7983),
        }),
    });
    // A later chunk with the same counts but no cache counter.
    acc.set_usage(OpenAIUsage {
        prompt_tokens: 10000,
        completion_tokens: 2,
        total_tokens: 10002,
        prompt_tokens_details: None,
    });
    let v = acc.finish("id", 0, "m");
    assert_eq!(
        v["usage"]["prompt_tokens_details"]["cached_tokens"].as_u64(),
        Some(7983),
        "el contador de cache no debe perderse al llegar un chunk posterior sin el campo"
    );
    assert_eq!(v["usage"]["prompt_tokens"], 10000);
}

/// The reverse order must converge to the same value.
#[test]
fn set_usage_preserves_cached_tokens_from_later_chunk() {
    let mut acc = ResponseAccumulator::new();
    acc.set_usage(OpenAIUsage {
        prompt_tokens: 10000,
        completion_tokens: 2,
        total_tokens: 10002,
        prompt_tokens_details: None,
    });
    acc.set_usage(OpenAIUsage {
        prompt_tokens: 10000,
        completion_tokens: 2,
        total_tokens: 10002,
        prompt_tokens_details: Some(PromptTokensDetails {
            cached_tokens: Some(7983),
        }),
    });
    let v = acc.finish("id", 0, "m");
    assert_eq!(
        v["usage"]["prompt_tokens_details"]["cached_tokens"].as_u64(),
        Some(7983)
    );
}

/// Anthropic reports prompt tokens on `message_start` and output tokens on
/// `message_delta`. The prompt count must survive the second chunk.
#[test]
fn set_usage_preserves_prompt_tokens_from_first_chunk() {
    let mut acc = ResponseAccumulator::new();
    acc.set_usage(OpenAIUsage {
        prompt_tokens: 1500,
        completion_tokens: 1,
        total_tokens: 1501,
        prompt_tokens_details: None,
    });
    // `message_delta.usage` omits `input_tokens` and sends a zero sentinel.
    acc.set_usage(OpenAIUsage {
        prompt_tokens: 0,
        completion_tokens: 250,
        total_tokens: 1750,
        prompt_tokens_details: None,
    });
    let v = acc.finish("id", 0, "m");
    assert_eq!(v["usage"]["prompt_tokens"], 1500);
    assert_eq!(v["usage"]["completion_tokens"], 250);
    assert_eq!(v["usage"]["total_tokens"], 1750);
}

/// Repeated identical usage, as the streaming loop produces by pushing the
/// merged value on every chunk, must be idempotent.
#[test]
fn set_usage_is_idempotent_for_repeated_identical_values() {
    let mut acc = ResponseAccumulator::new();
    let usage = OpenAIUsage {
        prompt_tokens: 10000,
        completion_tokens: 2,
        total_tokens: 10002,
        prompt_tokens_details: Some(PromptTokensDetails {
            cached_tokens: Some(7983),
        }),
    };
    for _ in 0..5 {
        acc.set_usage(usage.clone());
    }
    let v = acc.finish("id", 0, "m");
    assert_eq!(
        v["usage"]["prompt_tokens_details"]["cached_tokens"].as_u64(),
        Some(7983)
    );
    assert_eq!(v["usage"]["total_tokens"], 10002);
}

#[test]
fn partial_flag_and_content_text() {
    let mut acc = ResponseAccumulator::new();
    acc.append_openai_raw(r#"{"choices":[{"delta":{"content":"part1"}}]}"#);
    acc.append_openai_raw(r#"{"choices":[{"delta":{"content":" part2"}}]}"#);
    acc.mark_partial();
    assert!(acc.is_partial());
    assert_eq!(acc.content_text(), "part1 part2");
    let v = acc.finish("id", 0, "m");
    assert_eq!(v["choices"][0]["message"]["partial"], Value::Bool(true));
}

#[test]
fn append_reasoning_and_tool_call() {
    let mut acc = ResponseAccumulator::new();
    acc.append_reasoning("thought 1 ");
    acc.append_reasoning("thought 2");
    acc.append_openai_tool_call(Some("call_1"), "get_time", r#"{"zone":"UTC"}"#);
    let v = acc.finish("id", 0, "m");
    assert_eq!(
        v["choices"][0]["message"]["reasoning_content"],
        "thought 1 thought 2"
    );
    assert_eq!(v["choices"][0]["message"]["tool_calls"][0]["id"], "call_1");
}

#[test]
fn normalize_reasoning_field_to_reasoning_content() {
    let p = r#"{"id":"x","object":"chat.completion.chunk","created":0,"model":"m","choices":[{"index":0,"delta":{"content":"","role":"assistant","reasoning":" Need"},"finish_reason":null}]}"#;
    let norm = normalize_nonstandard_reasoning_fields(p).unwrap();
    assert!(norm.contains("\"reasoning_content\"") && !norm.contains("\"reasoning\":"));
    let v: Value = serde_json::from_str(&norm).unwrap();
    assert_eq!(v["choices"][0]["delta"]["reasoning_content"], " Need");
}

#[test]
fn normalize_reasoning_details_array() {
    let p = r#"{"choices":[{"delta":{"reasoning_details":[{"text":"Need"},{"text":" to"}]}}]}"#;
    let norm = normalize_nonstandard_reasoning_fields(p).unwrap();
    let v: Value = serde_json::from_str(&norm).unwrap();
    assert_eq!(v["choices"][0]["delta"]["reasoning_content"], "Need to");
    assert!(v["choices"][0]["delta"].get("reasoning_details").is_none());
}

#[test]
fn normalize_standard_and_none_reasoning() {
    assert!(
        normalize_nonstandard_reasoning_fields(
            r#"{"choices":[{"delta":{"reasoning_content":"hi"}}]}"#
        )
        .is_none()
    );
    assert!(
        normalize_nonstandard_reasoning_fields(r#"{"choices":[{"delta":{"content":"hi"}}]}"#)
            .is_none()
    );
    assert_eq!(
        extract_reasoning_content(r#"{"choices":[{"delta":{"reasoning_content":" step"}}]}"#),
        Some(" step")
    );
    assert!(extract_reasoning_content(r#"{"choices":[{"delta":{"content":"hi"}}]}"#).is_none());
}

#[test]
fn response_accumulator_zeroizes_buffers_on_drop() {
    assert!(std::mem::needs_drop::<ResponseAccumulator>());

    let mut acc = ResponseAccumulator::new();
    acc.append_openai_raw(r#"{"choices":[{"delta":{"content":"sensitive content"}}]}"#);
    acc.append_reasoning("sensitive reasoning");
    acc.append_raw_line(r#"data: {"secret":"raw_line"}"#);
    acc.append_openai_tool_call(Some("call_secret"), "secret_tool", r#"{"key":"value"}"#);
    assert!(!acc.is_completely_empty());

    // Exercise the exact zeroization routine invoked by `Drop::drop`.
    acc.zeroize_buffers();
    assert!(acc.is_completely_empty());
    assert!(acc.content_text().is_empty());
    assert!(acc.raw_response_body().is_empty());

    let v = acc.finish("id", 0, "m");
    assert_eq!(v["choices"][0]["message"]["content"], Value::Null);
    assert!(
        v["choices"][0]["message"]
            .get("reasoning_content")
            .is_none()
    );
    assert!(v["choices"][0]["message"].get("tool_calls").is_none());
    assert!(v.get("raw_response_body").is_none());

    drop(acc);
}

mod extra;
