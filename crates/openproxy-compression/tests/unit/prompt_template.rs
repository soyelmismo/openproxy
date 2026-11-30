use super::*;
use serde_json::json;

fn msg(role: &str, content: &str) -> OpenAIMessage {
    OpenAIMessage {
        role: role.to_string(),
        content: Some(Value::String(content.to_string())),
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extra: serde_json::Map::new(),
    }
}

#[test]
fn detects_only_the_pinned_qwen_coder_model() {
    assert!(is_qwen3_coder_next("qwen3-coder-next"));
    assert!(is_qwen3_coder_next("kiro/Qwen3-Coder-Next"));
    assert!(!is_qwen3_coder_next("qwen3-32b"));
    assert!(!is_qwen3_coder_next("qwen3-coder"));
    assert!(!is_qwen3_coder_next("claude-opus-5.5"));
}

#[test]
fn renders_roles_tools_and_generation_prompt() {
    let messages = vec![
        msg("system", "You are a helpful assistant."),
        msg("user", "What is the weather in Madrid?"),
    ];
    let tools = vec![json!({
        "type": "function",
        "function": {
            "name": "get_weather",
            "description": "Get the current weather for a city.",
            "parameters": {
                "type": "object",
                "properties": {"city": {"type": "string"}},
                "required": ["city"]
            }
        }
    })];
    let rendered = render_qwen3_coder_next_prompt(&messages, Some(&tools)).unwrap();
    assert!(rendered.starts_with("<|im_start|>system\nYou are a helpful assistant."));
    assert!(rendered.contains("<name>get_weather</name>"));
    assert!(rendered.contains("<|im_start|>user\nWhat is the weather in Madrid?"));
    assert!(rendered.ends_with("<|im_start|>assistant\n"));
}

#[test]
fn assistant_tool_call_arguments_are_parsed_as_mapping() {
    let messages = vec![OpenAIMessage {
        role: "assistant".to_string(),
        content: Some(Value::Null),
        name: None,
        tool_call_id: None,
        tool_calls: Some(vec![json!({
            "id": "call_1",
            "type": "function",
            "function": {"name": "get_weather", "arguments": "{\"city\":\"Madrid\"}"}
        })]),
        extra: serde_json::Map::new(),
    }];
    let rendered = render_qwen3_coder_next_prompt(&messages, None).unwrap();
    assert!(rendered.contains("<function=get_weather>"));
    assert!(rendered.contains("<parameter=city>\nMadrid"));
}

#[test]
fn media_and_malformed_tool_calls_fall_back_instead_of_rendering_base64() {
    let media = OpenAIMessage {
        role: "user".to_string(),
        content: Some(json!([{
            "type": "image_url",
            "image_url": {"url": format!("data:image/png;base64,{}", "A".repeat(100_000))}
        }])),
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extra: serde_json::Map::new(),
    };
    assert_eq!(
        render_qwen3_coder_next_prompt(&[media], None),
        Err(PromptRenderError::UnsupportedMedia)
    );

    let bad_call = OpenAIMessage {
        role: "assistant".to_string(),
        content: Some(Value::Null),
        name: None,
        tool_call_id: None,
        tool_calls: Some(vec![json!({
            "function": {"name": "x", "arguments": "not-json"}
        })]),
        extra: serde_json::Map::new(),
    };
    assert_eq!(
        render_qwen3_coder_next_prompt(&[bad_call], None),
        Err(PromptRenderError::MalformedToolCall)
    );
}

#[test]
fn rejects_oversized_tool_call_arguments_before_parsing() {
    let huge_raw = format!(
        "{{\"blob\":\"{}\"}}",
        "a".repeat(MAX_RENDER_INPUT_BYTES + 64)
    );
    let oversized_str_call = OpenAIMessage {
        role: "assistant".to_string(),
        content: Some(Value::Null),
        name: None,
        tool_call_id: None,
        tool_calls: Some(vec![json!({
            "id": "call_big",
            "type": "function",
            "function": {"name": "write_file", "arguments": huge_raw}
        })]),
        extra: serde_json::Map::new(),
    };
    assert_eq!(
        render_qwen3_coder_next_prompt(&[oversized_str_call], None),
        Err(PromptRenderError::Oversized)
    );

    let oversized_obj_call = OpenAIMessage {
        role: "assistant".to_string(),
        content: Some(Value::Null),
        name: None,
        tool_call_id: None,
        tool_calls: Some(vec![json!({
            "id": "call_obj",
            "type": "function",
            "function": {
                "name": "write_file",
                "arguments": {"blob": "b".repeat(MAX_RENDER_INPUT_BYTES + 64)}
            }
        })]),
        extra: serde_json::Map::new(),
    };
    assert_eq!(
        render_qwen3_coder_next_prompt(&[oversized_obj_call], None),
        Err(PromptRenderError::Oversized)
    );
}

#[test]
fn rejects_excessive_empty_messages_and_tool_calls() {
    let many_empty: Vec<OpenAIMessage> =
        (0..=MAX_RENDER_MESSAGES).map(|_| msg("user", "")).collect();
    assert_eq!(
        render_qwen3_coder_next_prompt(&many_empty, None),
        Err(PromptRenderError::Oversized)
    );

    let many_calls: Vec<Value> = (0..=MAX_RENDER_TOOL_CALLS)
        .map(|i| {
            json!({
                "id": format!("call_{i}"),
                "type": "function",
                "function": {"name": "ping", "arguments": "{}"}
            })
        })
        .collect();
    let msg_many_calls = OpenAIMessage {
        role: "assistant".to_string(),
        content: Some(Value::Null),
        name: None,
        tool_call_id: None,
        tool_calls: Some(many_calls),
        extra: serde_json::Map::new(),
    };
    assert_eq!(
        render_qwen3_coder_next_prompt(&[msg_many_calls], None),
        Err(PromptRenderError::Oversized)
    );
}

#[test]
fn embedded_template_hash_matches_manifest_constant() {
    let manifest = include_str!("../../assets/tokenizers/manifest.json");
    let v: Value = serde_json::from_str(manifest).unwrap();
    let template = v["templates"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == "qwen3-coder-next-chat-template")
        .unwrap();
    assert_eq!(
        template["sha256"].as_str().unwrap(),
        QWEN3_CODER_NEXT_TEMPLATE_SHA256
    );
    assert_eq!(
        template["bytes"].as_u64().unwrap() as usize,
        QWEN3_CODER_NEXT_TEMPLATE.len()
    );
}

#[test]
fn prompt_template_rejects_excessive_tools_and_json_nodes() {
    let user_msg = OpenAIMessage {
        role: "user".to_string(),
        content: Some(Value::String("hi".to_string())),
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extra: serde_json::Map::new(),
    };

    // > 256 tools must fail fast with Oversized.
    let many_tools: Vec<Value> = (0..=MAX_RENDER_TOOLS)
        .map(|i| {
            json!({
                "type": "function",
                "function": { "name": format!("t{i}"), "parameters": { "type": "object" } }
            })
        })
        .collect();
    assert_eq!(
        render_qwen3_coder_next_prompt(std::slice::from_ref(&user_msg), Some(&many_tools)),
        Err(PromptRenderError::Oversized)
    );

    // Excess JSON nodes (> MAX_RENDER_JSON_NODES) inside tool schema must fail fast with Oversized.
    let huge_enum: Vec<Value> = (0..=MAX_RENDER_JSON_NODES).map(|i| json!(i)).collect();
    let bloated_tool = vec![json!({
        "type": "function",
        "function": {
            "name": "bloated",
            "parameters": { "type": "object", "enum": huge_enum }
        }
    })];
    assert_eq!(
        render_qwen3_coder_next_prompt(&[user_msg], Some(&bloated_tool)),
        Err(PromptRenderError::Oversized)
    );
}
