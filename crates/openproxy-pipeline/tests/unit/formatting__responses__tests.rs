use super::*;

#[test]
fn test_format_responses_tools_preserves_and_defaults_strict_false() {
    let tools = vec![
        json!({
            "type": "function",
            "function": {
                "name": "bash",
                "description": "Execute shell command",
                "parameters": { "type": "object" }
            }
        }),
        json!({
            "type": "function",
            "name": "read",
            "description": "Read file",
            "parameters": { "type": "object" },
            "strict": true
        }),
        json!({
            "type": "function",
            "name": "write",
            "description": "Write file",
            "parameters": { "type": "object" }
        }),
    ];

    let formatted = format_responses_tools(Some(&tools)).expect("formatted tools");
    let arr = formatted.as_array().expect("array");
    assert_eq!(arr.len(), 3);

    // Nested function tool defaults strict to false
    assert_eq!(arr[0]["name"], "bash");
    assert_eq!(arr[0]["strict"], false);

    // Flat function tool with strict: true preserves it
    assert_eq!(arr[1]["name"], "read");
    assert_eq!(arr[1]["strict"], true);

    // Flat function tool without strict defaults to false
    assert_eq!(arr[2]["name"], "write");
    assert_eq!(arr[2]["strict"], false);
}

#[test]
fn test_messages_to_responses_input_preserves_encrypted_reasoning() {
    let mut extra = serde_json::Map::new();
    extra.insert(
        "reasoning_encrypted_content".to_string(),
        Value::String("gAAAAABsecret_token".to_string()),
    );
    extra.insert(
        "reasoning_id".to_string(),
        Value::String("rs_abc123".to_string()),
    );
    extra.insert(
        "reasoning_summary".to_string(),
        json!([{ "type": "summary_text", "text": "Plan: read then edit" }]),
    );

    let messages = vec![
        OpenAIMessage {
            role: "assistant".to_string(),
            content: Some(Value::String("Calling read tool...".to_string())),
            name: None,
            tool_call_id: None,
            tool_calls: Some(vec![json!({
                "id": "call_1",
                "type": "function",
                "function": { "name": "read", "arguments": "{\"path\":\"foo.txt\"}" }
            })]),
            extra,
        },
        OpenAIMessage {
            role: "tool".to_string(),
            content: Some(Value::String("file content".to_string())),
            name: None,
            tool_call_id: Some("call_1".to_string()),
            tool_calls: None,
            extra: serde_json::Map::new(),
        },
    ];

    let input_val = messages_to_responses_input(&messages).expect("ok");
    let items = input_val.as_array().expect("items array");

    // First item should be the reconstructed reasoning block
    let r_item = &items[0];
    assert_eq!(r_item["type"], "reasoning");
    assert_eq!(r_item["id"], "rs_abc123");
    assert_eq!(r_item["encrypted_content"], "gAAAAABsecret_token");
    assert_eq!(r_item["summary"][0]["text"], "Plan: read then edit");

    // Next item is assistant message
    assert_eq!(items[1]["role"], "assistant");

    // Next item is function_call
    assert_eq!(items[2]["type"], "function_call");
    assert_eq!(items[2]["call_id"], "call_1");

    // Next item is function_call_output
    assert_eq!(items[3]["type"], "function_call_output");
    assert_eq!(items[3]["call_id"], "call_1");
}

#[test]
fn test_apply_responses_reasoning_and_tier_sets_include_for_muse() {
    let mut obj = serde_json::Map::new();
    obj.insert(
        "model".to_string(),
        Value::String("muse-spark-1.3-contributor-free".to_string()),
    );

    apply_responses_reasoning_and_tier(&mut obj, None);

    assert_eq!(obj["include"], json!(["reasoning.encrypted_content"]));
    assert_eq!(obj["reasoning"]["summary"], "auto");
    assert_eq!(obj["reasoning"]["effort"], "medium");
}

#[test]
fn test_responses_formatter_preserves_max_output_tokens_and_reasoning_summary() {
    use crate::formatting::TargetFormatter;
    use crate::formatting::test_helpers::{test_model, test_req};
    use openproxy_adapters::adapters::ProviderAdapterEnum;
    use openproxy_types::OpenAIRequest;

    let formatter = ResponsesFormatter;
    let adapter = ProviderAdapterEnum::from_provider_id("codex").expect("codex adapter");
    let model = test_model();

    let mut extra = serde_json::Map::new();
    extra.insert(
        "reasoning_effort".to_string(),
        Value::String("high".to_string()),
    );
    extra.insert(
        "reasoning_summary".to_string(),
        Value::String("concise".to_string()),
    );

    let openai_req = OpenAIRequest {
        model: "gpt-5".to_string(),
        messages: vec![OpenAIMessage {
            role: "user".to_string(),
            content: Some(Value::String("hi".to_string())),
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extra: serde_json::Map::new(),
        }],
        tools: None,
        tool_choice: None,
        user: None,
        extra,
        temperature: None,
        max_tokens: Some(2048),
        top_p: None,
        top_k: None,
        stream: false,
        stop: None,
    };
    let pipeline_req = test_req(openai_req.clone());
    let bytes = formatter
        .format_request(&pipeline_req, &model, &openai_req.messages, false, &adapter)
        .expect("format request");
    let body: Value = serde_json::from_slice(&bytes).expect("json");
    assert_eq!(body["max_output_tokens"], json!(2048));
    assert_eq!(body["reasoning"]["effort"], "high");
    assert_eq!(body["reasoning"]["summary"], "concise");
}

#[test]
fn codex_summary_delivery_survives_formatter_and_adapter_only_for_codex() {
    use crate::formatting::test_helpers::{test_model, test_req};
    use openproxy_adapters::adapters::ProviderAdapterEnum;
    use openproxy_types::{OpenAIRequest, TargetFormat};
    let model = test_model();
    let request:OpenAIRequest=serde_json::from_value(json!({
        "model":"gpt-6", "messages":[{"role":"user","content":"test"}],"stream":true,
        "reasoning_summary":"auto", "stream_options":{"include_usage":true,"reasoning_summary_delivery":"sequential_cutoff"}
    })).unwrap();
    let req = test_req(request);
    for id in ["codex", "opencode-go"] {
        let adapter = ProviderAdapterEnum::from_provider_id(id).unwrap();
        let bytes = ResponsesFormatter
            .format_request(&req, &model, &req.openai_request.messages, true, &adapter)
            .unwrap();
        let wire = adapter
            .wrap_request_body(
                bytes,
                TargetFormat::Responses,
                &model.model_id,
                &Default::default(),
            )
            .unwrap();
        let obj: Value = serde_json::from_slice(&wire).unwrap();
        if id == "codex" {
            assert_eq!(obj["reasoning"], json!({"summary":"auto"}));
            assert_eq!(
                obj["stream_options"],
                json!({"reasoning_summary_delivery":"sequential_cutoff"})
            );
            assert_eq!(obj["include"], json!(["reasoning.encrypted_content"]));
        } else {
            assert!(obj.get("stream_options").is_none());
        }
    }
}
