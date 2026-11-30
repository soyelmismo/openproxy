use super::tests::openai_req_with;
use crate::translation::*;
use openproxy_types::OpenAIMessage;
use serde_json::{Value, json};

fn make_msg(
    role: &str,
    content: Option<Value>,
    tool_call_id: Option<&str>,
    tool_calls: Option<Vec<Value>>,
) -> OpenAIMessage {
    OpenAIMessage {
        role: role.into(),
        content,
        name: None,
        tool_call_id: tool_call_id.map(String::from),
        tool_calls,
        extra: serde_json::Map::new(),
    }
}

#[test]
fn minimax_tools_with_empty_name_are_filtered_out() {
    let mut req = openai_req_with(vec![("user", "go")]);
    req.tools = Some(vec![
        json!({"type": "function", "function": {"name": "valid_tool", "description": "fine", "parameters": {"type": "object"}}}),
        json!({"type": "function", "function": {"name": "", "description": "empty", "parameters": {"type": "object"}}}),
        json!({"type": "function", "function": {"description": "no name", "parameters": {"type": "object"}}}),
    ]);
    let tools = openai_to_anthropic(&req, "c", &req.messages, false)
        .tools
        .unwrap();
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0]["name"], "valid_tool");
}

#[test]
fn minimax_assistant_tool_calls_translated_to_tool_use_blocks() {
    let mut req = openai_req_with(vec![]);
    req.messages = vec![
        make_msg(
            "user",
            Some(json!("What's the weather in Paris?")),
            None,
            None,
        ),
        make_msg(
            "assistant",
            Some(Value::Null),
            None,
            Some(vec![
                json!({"id": "call_abc123", "type": "function", "function": { "name": "get_weather", "arguments": "{\"city\": \"Paris\"}" }}),
            ]),
        ),
    ];
    let out = openai_to_anthropic(&req, "c", &req.messages, false);
    let blocks = out.messages[1].content.as_array().unwrap();
    assert_eq!(
        (
            blocks[0]["type"].as_str(),
            blocks[0]["id"].as_str(),
            blocks[0]["name"].as_str()
        ),
        (Some("tool_use"), Some("call_abc123"), Some("get_weather"))
    );
    assert_eq!(blocks[0]["input"]["city"], "Paris");
}

#[test]
fn minimax_tool_role_messages_translated_to_tool_result_blocks() {
    let mut req = openai_req_with(vec![]);
    req.messages = vec![
        make_msg("user", Some(json!("weather?")), None, None),
        make_msg(
            "assistant",
            Some(Value::Null),
            None,
            Some(vec![
                json!({"id": "call_xyz", "type": "function", "function": {"name": "get_weather", "arguments": "{}"}}),
            ]),
        ),
        make_msg(
            "tool",
            Some(json!("{\"temp\": 18}")),
            Some("call_xyz"),
            None,
        ),
    ];
    let out = openai_to_anthropic(&req, "c", &req.messages, false);
    let blocks = out.messages[2].content.as_array().unwrap();
    assert_eq!(
        (
            blocks[0]["type"].as_str(),
            blocks[0]["tool_use_id"].as_str()
        ),
        (Some("tool_result"), Some("call_xyz"))
    );
    assert_eq!(blocks[0]["content"], "{\"temp\": 18}");
}

#[test]
fn minimax_assistant_tool_calls_with_empty_name_are_skipped() {
    let mut req = openai_req_with(vec![]);
    req.messages = vec![
        make_msg("user", Some(json!("go")), None, None),
        make_msg(
            "assistant",
            Some(json!("Thinking...")),
            None,
            Some(vec![
                json!({"id": "call_1", "type": "function", "function": {"name": "", "arguments": "{}"}}),
                json!({"id": "call_2", "type": "function", "function": {"name": "valid_tool", "arguments": "{\"x\":1}"}}),
            ]),
        ),
    ];
    let blocks = openai_to_anthropic(&req, "c", &req.messages, false).messages[1]
        .content
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(
        (blocks[0]["type"].as_str(), blocks[0]["text"].as_str()),
        (Some("text"), Some("Thinking..."))
    );
    assert_eq!(
        (blocks[1]["type"].as_str(), blocks[1]["name"].as_str()),
        (Some("tool_use"), Some("valid_tool"))
    );
}

#[test]
fn minimax_tool_calls_with_empty_arguments_become_empty_object() {
    let mut req = openai_req_with(vec![]);
    req.messages = vec![make_msg(
        "assistant",
        Some(Value::Null),
        None,
        Some(vec![
            json!({"id": "call_1", "type": "function", "function": {"name": "no_args_tool", "arguments": ""}}),
        ]),
    )];
    let blocks = openai_to_anthropic(&req, "c", &req.messages, false).messages[0]
        .content
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(
        (blocks[0]["type"].as_str(), &blocks[0]["input"]),
        (Some("tool_use"), &json!({}))
    );
}

#[test]
fn minimax_full_tool_round_trip_request_shape() {
    let mut req = openai_req_with(vec![]);
    req.model = "MiniMax-M3".into();
    req.tools = Some(vec![
        json!({"type": "function", "function": {"name": "get_weather", "description": "Get weather for a city", "parameters": {"type": "object", "properties": {"city": {"type": "string"}}, "required": ["city"]}}}),
    ]);
    req.tool_choice = Some(json!("auto"));
    req.messages = vec![
        make_msg(
            "user",
            Some(json!("What's the weather in Paris?")),
            None,
            None,
        ),
        make_msg(
            "assistant",
            Some(Value::Null),
            None,
            Some(vec![
                json!({"id": "call_1", "type": "function", "function": {"name": "get_weather", "arguments": "{\"city\":\"Paris\"}"}}),
            ]),
        ),
        make_msg(
            "tool",
            Some(json!("{\"temp\":18,\"unit\":\"c\"}")),
            Some("call_1"),
            None,
        ),
    ];
    let out = openai_to_anthropic(&req, "c", &req.messages, false);
    assert_eq!(out.tools.as_ref().unwrap()[0]["name"], "get_weather");
    assert_eq!(out.tool_choice.as_ref().unwrap(), &json!({"type": "auto"}));
    assert_eq!(out.messages.len(), 3);
    assert_eq!(
        out.messages[1].content.as_array().unwrap()[0]["name"],
        "get_weather"
    );
    assert_eq!(
        out.messages[2].content.as_array().unwrap()[0]["content"],
        "{\"temp\":18,\"unit\":\"c\"}"
    );
}

#[test]
fn minimax_tool_result_then_user_merges_into_single_user_message() {
    let mut req = openai_req_with(vec![]);
    req.messages = vec![
        make_msg("user", Some(json!("que falta?")), None, None),
        make_msg(
            "assistant",
            Some(json!("Veo cómo se renderiza:")),
            None,
            None,
        ),
        make_msg(
            "assistant",
            Some(json!("Eso no es el render del bloque...")),
            None,
            None,
        ),
        make_msg(
            "assistant",
            Some(json!("El bloque core/html no tiene render_callback...")),
            None,
            None,
        ),
        make_msg(
            "user",
            Some(json!(
                "You've reached the maximum number of tool-calling iterations."
            )),
            None,
            None,
        ),
        make_msg(
            "assistant",
            Some(json!("**0 placeholders sin reemplazar.**")),
            None,
            None,
        ),
        make_msg(
            "assistant",
            Some(Value::Null),
            None,
            Some(vec![
                json!({"id":"call_A","type":"function","function":{"name":"tool_a","arguments":"{}"}}),
            ]),
        ),
        make_msg("tool", Some(json!("result A")), Some("call_A"), None),
        make_msg(
            "assistant",
            Some(Value::Null),
            None,
            Some(vec![
                json!({"id":"call_B","type":"function","function":{"name":"tool_b","arguments":"{}"}}),
            ]),
        ),
        make_msg("tool", Some(json!("result B")), Some("call_B"), None),
        make_msg(
            "assistant",
            Some(Value::Null),
            None,
            Some(vec![
                json!({"id":"call_C","type":"function","function":{"name":"tool_c","arguments":"{}"}}),
            ]),
        ),
        make_msg("tool", Some(json!("result C")), Some("call_C"), None),
        make_msg("user", Some(json!("no se que mecanismo es...")), None, None),
    ];
    let out = openai_to_anthropic(&req, "c", &req.messages, false);
    for (i, w) in out.messages.windows(2).enumerate() {
        assert_ne!(w[1].role, w[0].role, "consecutive same role at {i}");
    }
    let last = &out.messages[8];
    assert_eq!(last.role, "user");
    let blocks = last.content.as_array().unwrap();
    assert_eq!(
        (
            blocks[0]["type"].as_str(),
            blocks[0]["tool_use_id"].as_str(),
            blocks[0]["content"].as_str()
        ),
        (Some("tool_result"), Some("call_C"), Some("result C"))
    );
    assert_eq!(
        (blocks[1]["type"].as_str(), blocks[1]["text"].as_str()),
        (Some("text"), Some("no se que mecanismo es..."))
    );
}

#[tokio::test]
async fn openai_to_anthropic_sse_stream_translates_chunks() {
    use futures_util::StreamExt;
    let chunks = vec![
        bytes::Bytes::from("data: {\"choices\":[{\"delta\":{\"content\":\"Hello\"}}]}\n\n"),
        bytes::Bytes::from("data: {\"choices\":[{\"delta\":{\"content\":\" world\"}}]}\n\n"),
        bytes::Bytes::from("data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n"),
        bytes::Bytes::from("data: [DONE]\n\n"),
    ];
    let sse_stream = OpenAIToAnthropicSseStream::new(
        futures_util::stream::iter(chunks),
        "msg_test".into(),
        "claude-3".into(),
    );
    let results: Vec<bytes::Bytes> = sse_stream.map(|r| r.unwrap()).collect().await;
    assert_eq!(results.len(), 3);
    let s0 = std::str::from_utf8(&results[0]).unwrap();
    assert!(s0.contains("event: message_start") && s0.contains("Hello"));
    assert!(std::str::from_utf8(&results[1]).unwrap().contains("world"));
    assert!(
        std::str::from_utf8(&results[2])
            .unwrap()
            .contains("event: message_stop")
    );
}

#[test]
fn anthropic_sse_forwards_cached_usage() {
    let event = AnthropicSseEvent::MessageDelta {
        delta: json!({"stop_reason": "end_turn"}),
        usage: Some(crate::translation::types::AnthropicUsage {
            input_tokens: 50,
            output_tokens: 100,
            cache_read_input_tokens: Some(500),
            cache_creation_input_tokens: Some(100),
        }),
    };
    let chunks = anthropic_sse_to_openai_chunks(&event, "cmpl_1", 123456, "claude-3-5-sonnet");
    assert_eq!(chunks.len(), 1);
    let v: Value = serde_json::from_str(chunks[0].strip_prefix("data: ").unwrap().trim()).unwrap();
    assert_eq!(
        (
            v["usage"]["prompt_tokens"].as_u64(),
            v["usage"]["completion_tokens"].as_u64(),
            v["usage"]["total_tokens"].as_u64()
        ),
        (Some(650), Some(100), Some(750))
    );
    assert_eq!(v["usage"]["prompt_tokens_details"]["cached_tokens"], 500);
}

#[test]
fn map_finish_reason_maps_all_tool_calling_variants() {
    for reason in [
        "tool_use",
        "tool_call",
        "tool_calls",
        "toolUse",
        "toolCall",
        "toolCalls",
    ] {
        assert_eq!(map_finish_reason(reason), "tool_calls");
    }
}

#[test]
fn anthropic_to_openai_maps_tool_call_stop_reasons() {
    for stop_reason in ["tool_use", "tool_call", "tool_calls"] {
        let raw = json!({
            "id": "msg_tc",
            "type": "message",
            "role": "assistant",
            "content": [{
                "type": "tool_use",
                "id": "call_1",
                "name": "get_weather",
                "input": {"city": "Tokyo"}
            }],
            "model": "MiniMax-M3",
            "stop_reason": stop_reason,
            "usage": { "input_tokens": 10, "output_tokens": 20 }
        });
        let out = anthropic_to_openai(&serde_json::from_value(raw).unwrap());
        assert_eq!(out.choices[0].finish_reason.as_deref(), Some("tool_calls"));
    }
}

#[test]
fn anthropic_sse_forwards_tool_calls_finish_reason() {
    for stop_reason in ["tool_use", "tool_call", "tool_calls"] {
        let event = AnthropicSseEvent::MessageDelta {
            delta: json!({"stop_reason": stop_reason}),
            usage: None,
        };
        let chunks = anthropic_sse_to_openai_chunks(&event, "cmpl_1", 123456, "claude-3-5-sonnet");
        assert_eq!(chunks.len(), 1);
        let v: Value =
            serde_json::from_str(chunks[0].strip_prefix("data: ").unwrap().trim()).unwrap();
        assert_eq!(v["choices"][0]["finish_reason"], "tool_calls");
    }
}

#[tokio::test]
async fn openai_to_anthropic_sse_stream_preserves_trailing_usage_after_finish_reason() {
    use futures_util::StreamExt;
    let chunks = vec![
        bytes::Bytes::from("data: {\"choices\":[{\"delta\":{\"content\":\"Hi\"}}]}\n\n"),
        bytes::Bytes::from("data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"length\"}]}\n\n"),
        bytes::Bytes::from(
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":10,\"completion_tokens\":42,\"total_tokens\":52}}\n\n",
        ),
        bytes::Bytes::from("data: [DONE]\n\n"),
    ];
    let sse_stream = OpenAIToAnthropicSseStream::new(
        futures_util::stream::iter(chunks),
        "msg_usage".into(),
        "claude-3".into(),
    );
    let results: Vec<bytes::Bytes> = sse_stream.map(|r| r.unwrap()).collect().await;
    let joined: String = results
        .iter()
        .map(|b| std::str::from_utf8(b).unwrap())
        .collect();
    assert!(
        joined.contains("\"stop_reason\":\"max_tokens\""),
        "missing mapped stop_reason: {joined}"
    );
    assert!(
        joined.contains("\"output_tokens\":42"),
        "trailing usage output_tokens lost: {joined}"
    );
    assert!(joined.contains("event: message_stop"));
}

#[tokio::test]
async fn openai_to_anthropic_sse_stream_forwards_error_event_without_synthetic_message() {
    use futures_util::StreamExt;
    let error_frame = concat!(
        "event: error\n",
        "data: {\"type\":\"error\",\"error\":{\"type\":\"api_error\",\"message\":\"boom\"}}\n\n"
    );
    let sse_stream = OpenAIToAnthropicSseStream::new(
        futures_util::stream::iter(vec![bytes::Bytes::from(error_frame)]),
        "msg_err".into(),
        "claude-3".into(),
    );
    let results: Vec<bytes::Bytes> = sse_stream.map(|r| r.unwrap()).collect().await;
    let joined: String = results
        .iter()
        .map(|b| std::str::from_utf8(b).unwrap())
        .collect();
    assert_eq!(joined, error_frame);
    assert!(!joined.contains("message_start"));
    assert!(!joined.contains("end_turn"));
    assert!(!joined.contains("message_stop"));
}

#[tokio::test]
async fn openai_to_anthropic_sse_stream_forwards_bare_error_data_payload() {
    use futures_util::StreamExt;
    let payload = r#"{"error":{"type":"overloaded_error","message":"try again"}}"#;
    let input = format!("data: {payload}\n\n");
    let sse_stream = OpenAIToAnthropicSseStream::new(
        futures_util::stream::iter(vec![bytes::Bytes::from(input)]),
        "msg_err2".into(),
        "claude-3".into(),
    );
    let results: Vec<bytes::Bytes> = sse_stream.map(|r| r.unwrap()).collect().await;
    let joined: String = results
        .iter()
        .map(|b| std::str::from_utf8(b).unwrap())
        .collect();
    assert_eq!(joined, format!("event: error\ndata: {payload}\n\n"));
    assert!(!joined.contains("message_start"));
    assert!(!joined.contains("end_turn"));
}
