use super::super::openai_to_anthropic;
use super::diagnostics::translate_anthropic_tool_choice_to_openai;
use super::identity::{
    CLAUDE_AGENT_SDK_IDENTITY, CLAUDE_CODE_CLI_IDENTITY, normalize_claude_client_identity,
};
use super::reverse::{anthropic_request_to_openai, map_openai_finish_reason_to_anthropic};
use openproxy_types::{OpenAIMessage, OpenAIRequest};
use serde_json::json;

#[test]
fn test_translate_anthropic_tool_choice_to_openai() {
    let anthropic_tc = json!({
        "type": "tool",
        "name": "get_weather"
    });

    let openai_tc = translate_anthropic_tool_choice_to_openai(anthropic_tc);

    assert_eq!(
        openai_tc,
        json!({
            "type": "function",
            "function": { "name": "get_weather" }
        })
    );

    let required_tc = json!({"type": "any"});
    assert_eq!(
        translate_anthropic_tool_choice_to_openai(required_tc),
        json!("required")
    );
}

#[test]
fn test_normalize_claude_client_identity() {
    assert_eq!(
        normalize_claude_client_identity(CLAUDE_AGENT_SDK_IDENTITY),
        CLAUDE_CODE_CLI_IDENTITY
    );
    let custom_prompt = "You are a specialized coding agent.";
    assert_eq!(
        normalize_claude_client_identity(custom_prompt),
        custom_prompt
    );
}

#[test]
fn test_openai_to_anthropic_response_format_json_schema_and_json_object() {
    use super::request::openai_to_anthropic;
    use openproxy_types::{OpenAIMessage, OpenAIRequest};

    let mut extra_schema = serde_json::Map::new();
    extra_schema.insert(
        "response_format".to_string(),
        json!({
            "type": "json_schema",
            "json_schema": {
                "name": "person",
                "strict": true,
                "schema": {
                    "type": "object",
                    "properties": { "name": { "type": "string" } },
                    "required": ["name"]
                }
            }
        }),
    );

    let req_schema = OpenAIRequest {
        model: "claude-sonnet-4-5".to_string(),
        messages: vec![OpenAIMessage {
            role: "user".to_string(),
            content: Some(json!("hi")),
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extra: serde_json::Map::new(),
        }],
        tools: None,
        tool_choice: None,
        user: None,
        extra: extra_schema,
        temperature: None,
        max_tokens: None,
        top_p: None,
        top_k: None,
        stream: false,
        stop: None,
    };

    let anthropic_schema = openai_to_anthropic(
        &req_schema,
        "claude-sonnet-4-5",
        &req_schema.messages,
        false,
    );
    assert_eq!(
        anthropic_schema.extra.get("output_config"),
        Some(&json!({
            "format": {
                "type": "json_schema",
                "schema": {
                    "type": "object",
                    "properties": { "name": { "type": "string" } },
                    "required": ["name"]
                }
            }
        }))
    );

    let mut extra_obj = serde_json::Map::new();
    extra_obj.insert(
        "response_format".to_string(),
        json!({ "type": "json_object" }),
    );
    let req_obj = OpenAIRequest {
        extra: extra_obj,
        ..req_schema
    };
    let anthropic_obj =
        openai_to_anthropic(&req_obj, "claude-sonnet-4-5", &req_obj.messages, false);
    assert_eq!(
        anthropic_obj.extra.get("output_config"),
        Some(&json!({
            "format": {
                "type": "json_schema",
                "schema": { "type": "object" }
            }
        }))
    );
}

#[test]
fn test_anthropic_thinking_sampling_constraints_text_format_and_tools() {
    let mut extra = serde_json::Map::new();
    extra.insert("reasoning_effort".to_string(), serde_json::json!("high"));
    extra.insert("text".to_string(), serde_json::json!({
        "format": {
            "type": "json_schema",
            "json_schema": { "schema": { "type": "object", "properties": { "a": { "type": "string" } } } }
        }
    }));

    let req = OpenAIRequest {
        model: "claude-sonnet-4-5".to_string(),
        messages: vec![OpenAIMessage {
            role: "user".to_string(),
            content: Some(serde_json::json!("hi")),
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extra: serde_json::Map::new(),
        }],
        temperature: Some(0.5),
        top_p: Some(0.8),
        top_k: Some(40),
        tools: Some(vec![
            serde_json::json!({"type": "bash_20250124", "name": "bash"}),
            serde_json::json!({"name": "flat_tool", "description": "desc", "input_schema": {"type": "object"}}),
        ]),
        extra,
        ..Default::default()
    };

    let anth = openai_to_anthropic(&req, "claude-sonnet-4-5", &req.messages, false);
    assert_eq!(anth.temperature, None);
    assert_eq!(anth.top_p, None);
    assert_eq!(anth.top_k, None);
    assert_eq!(anth.extra["output_config"]["format"]["type"], "json_schema");
    let tools = anth.tools.unwrap();
    assert_eq!(tools.len(), 2);
    assert_eq!(tools[0]["type"], "bash_20250124");
    assert_eq!(tools[1]["name"], "flat_tool");
}

#[test]
fn test_anthropic_reverse_preserves_thinking_effort_and_content_filter_refusal() {
    let mut extra_req = serde_json::Map::new();
    extra_req.insert(
        "thinking".to_string(),
        serde_json::json!({"type": "enabled", "budget_tokens": 4096}),
    );
    extra_req.insert(
        "output_config".to_string(),
        serde_json::json!({"effort": "high"}),
    );

    let anth_req = crate::translation::types::AnthropicRequest {
        model: "claude-sonnet-4-5".to_string(),
        messages: vec![],
        max_tokens: 1024,
        system: None,
        temperature: None,
        top_p: None,
        top_k: None,
        stop_sequences: None,
        tools: None,
        tool_choice: None,
        metadata: None,
        stream: false,
        extra: extra_req,
    };

    let openai_req = anthropic_request_to_openai(anth_req);
    assert_eq!(openai_req.extra["thinking"]["budget_tokens"], 4096);
    assert_eq!(openai_req.extra["reasoning_effort"], "high");
    assert_eq!(
        map_openai_finish_reason_to_anthropic(Some("content_filter")).as_deref(),
        Some("refusal")
    );
}

#[test]
fn test_translate_anthropic_tool_choice_auto_none_any_to_openai() {
    assert_eq!(
        translate_anthropic_tool_choice_to_openai(json!({"type": "auto"})),
        json!("auto")
    );
    assert_eq!(
        translate_anthropic_tool_choice_to_openai(json!({"type": "none"})),
        json!("none")
    );
    assert_eq!(
        translate_anthropic_tool_choice_to_openai(json!({"type": "any"})),
        json!("required")
    );
}

#[test]
fn test_openai_to_anthropic_preserves_output_config_effort() {
    let mut extra = serde_json::Map::new();
    extra.insert("reasoning_effort".to_string(), json!("high"));
    let req = OpenAIRequest {
        model: "claude-sonnet-4-5".to_string(),
        messages: vec![OpenAIMessage {
            role: "user".to_string(),
            content: Some(json!("hi")),
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extra: serde_json::Map::new(),
        }],
        extra,
        ..Default::default()
    };
    let anth = openai_to_anthropic(&req, "claude-sonnet-4-5", &req.messages, false);
    assert_eq!(anth.extra["output_config"]["effort"], "high");
}

#[test]
fn test_openai_response_to_anthropic_preserves_signed_thinking_array() {
    let resp = crate::translation::OpenAIResponse {
        id: "msg_1".to_string(),
        object: "chat.completion".to_string(),
        created: 0,
        model: "claude-sonnet-4-5".to_string(),
        choices: vec![crate::translation::Choice {
            index: 0,
            message: OpenAIMessage {
                role: "assistant".to_string(),
                content: Some(json!([
                    {"type": "thinking", "thinking": "hmm", "signature": "sig_123"},
                    {"type": "text", "text": "hello"}
                ])),
                name: None,
                tool_call_id: None,
                tool_calls: None,
                extra: serde_json::Map::new(),
            },
            finish_reason: Some("stop".to_string()),
        }],
        usage: None,
    };
    let anth = super::reverse::openai_response_to_anthropic(resp);
    assert_eq!(anth.content.len(), 2);
    assert_eq!(anth.content[0]["type"], "thinking");
    assert_eq!(anth.content[0]["signature"], "sig_123");
    assert_eq!(anth.content[1]["type"], "text");
    assert_eq!(anth.content[1]["text"], "hello");
}
