use super::*;

#[test]
fn test_responses_to_openai_translation() {
    let raw = serde_json::json!({
        "id": "resp_123",
        "object": "response",
        "created_at": 1789385067,
        "status": "completed",
        "model": "muse-spark-1.3-contributor-free",
        "output": [
            {
                "id": "rs_1",
                "type": "reasoning",
                "status": "completed"
            },
            {
                "id": "msg_1",
                "type": "message",
                "status": "completed",
                "role": "assistant",
                "content": [
                    {
                        "type": "output_text",
                        "text": "Hello world!"
                    }
                ]
            }
        ],
        "usage": {
            "input_tokens": 10,
            "output_tokens": 20,
            "total_tokens": 30
        }
    });

    let resp = responses_to_openai(&raw, "fallback-model").expect("translation succeeded");
    assert_eq!(resp.id, "resp_123");
    assert_eq!(resp.model, "muse-spark-1.3-contributor-free");
    assert_eq!(resp.created, 1789385067);
    assert_eq!(resp.choices.len(), 1);
    assert_eq!(
        resp.choices[0].message.content,
        Some(Value::String("Hello world!".to_string()))
    );
    assert_eq!(resp.choices[0].finish_reason, Some("stop".to_string()));

    let usage = resp.usage.expect("usage exists");
    assert_eq!(usage.prompt_tokens, 10);
    assert_eq!(usage.completion_tokens, 20);
    assert_eq!(usage.total_tokens, 30);
}

#[test]
fn test_responses_to_openai_tool_calls() {
    let raw = serde_json::json!({
        "id": "resp_tc",
        "created": 1789385000,
        "model": "gpt-5-test",
        "output": [
            {
                "id": "fc_1",
                "type": "function_call",
                "name": "get_weather",
                "arguments": "{\"city\":\"Paris\"}",
                "call_id": "call_123"
            }
        ]
    });

    let resp = responses_to_openai(&raw, "fallback").expect("translated tool calls");
    assert_eq!(
        resp.choices[0].finish_reason,
        Some("tool_calls".to_string())
    );
    let tool_calls = resp.choices[0].message.tool_calls.as_ref().unwrap();
    assert_eq!(tool_calls.len(), 1);
    assert_eq!(tool_calls[0]["id"], "call_123");
    assert_eq!(tool_calls[0]["function"]["name"], "get_weather");
}

#[test]
fn test_extract_responses_cached_tokens_variants() {
    let u1 = serde_json::json!({
        "prompt_tokens_details": {
            "prompt_cache_hit_tokens": 128
        }
    });
    assert_eq!(extract_responses_cached_tokens(&u1), Some(128));

    let u2 = serde_json::json!({
        "input_tokens_details": {
            "cache_read_input_tokens": 256
        }
    });
    assert_eq!(extract_responses_cached_tokens(&u2), Some(256));

    let u3 = serde_json::json!({
        "prompt_cache_hit_tokens": 5120,
        "cached_tokens": 0
    });
    assert_eq!(extract_responses_cached_tokens(&u3), Some(5120));

    let u4 = serde_json::json!({
        "cache_read_input_tokens": 64
    });
    assert_eq!(extract_responses_cached_tokens(&u4), Some(64));

    let u5 = serde_json::json!({
        "prompt_tokens_details": {
            "cached_tokens": 0,
            "cache_read_input_tokens": 128
        }
    });
    assert_eq!(extract_responses_cached_tokens(&u5), Some(128));

    let u6 = serde_json::json!({
        "input_token_details": {
            "cached_tokens": 512
        }
    });
    assert_eq!(extract_responses_cached_tokens(&u6), Some(512));

    let u7 = serde_json::json!({
        "prompt_token_details": {
            "cached_prompt_tokens": 1024
        }
    });
    assert_eq!(extract_responses_cached_tokens(&u7), Some(1024));
}

#[test]
fn test_responses_to_openai_preserves_reasoning_and_cached_tokens() {
    let raw = serde_json::json!({
        "id": "resp_reason",
        "model": "codex-test",
        "output": [
            {
                "type": "reasoning",
                "content": [
                    {
                        "type": "reasoning_text",
                        "text": "Internal thought trace."
                    }
                ]
            },
            {
                "type": "message",
                "role": "assistant",
                "content": "Result"
            }
        ],
        "usage": {
            "input_tokens": 50,
            "output_tokens": 10,
            "input_tokens_details": {
                "cache_read_input_tokens": 30
            }
        }
    });

    let resp = responses_to_openai(&raw, "fallback").expect("translated");
    let msg = &resp.choices[0].message;
    assert_eq!(
        msg.extra.get("reasoning_content").and_then(Value::as_str),
        Some("Internal thought trace.")
    );
    let usage = resp.usage.expect("usage");
    assert_eq!(
        usage
            .prompt_tokens_details
            .as_ref()
            .and_then(|d| d.cached_tokens),
        Some(30)
    );
}

#[test]
fn test_responses_to_openai_extracts_reasoning_summary_fallback() {
    let raw = serde_json::json!({
        "id": "resp_summary",
        "model": "codex-test",
        "output": [
            {
                "type": "reasoning",
                "content": [],
                "summary": ["Summarized thought."]
            },
            {
                "type": "message",
                "role": "assistant",
                "content": "Done"
            }
        ]
    });

    let resp = responses_to_openai(&raw, "fallback").expect("translated");
    let msg = &resp.choices[0].message;
    assert_eq!(
        msg.extra.get("reasoning_content").and_then(Value::as_str),
        Some("Summarized thought.")
    );
}
