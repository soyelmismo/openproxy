use super::*;
use openproxy_types::{OpenAIChoice, OpenAIMessage, OpenAIUsage};

fn sample_response() -> OpenAIResponse {
    OpenAIResponse {
        id: "chatcmpl-xyz".to_string(),
        object: "chat.completion".to_string(),
        created: 1_700_000_000,
        model: "gpt-x".to_string(),
        choices: vec![OpenAIChoice {
            index: 0,
            message: OpenAIMessage {
                role: "assistant".to_string(),
                content: Some(json!("hello world")),
                name: None,
                tool_call_id: None,
                tool_calls: None,
                extra: serde_json::Map::new(),
            },
            finish_reason: Some("stop".to_string()),
        }],
        usage: Some(OpenAIUsage {
            prompt_tokens: 10,
            completion_tokens: 5,
            total_tokens: 15,
            prompt_tokens_details: None,
        }),
    }
}

#[test]
fn envelope_carries_object_response_id_and_output() {
    let v = sample_response().to_responses_envelope();
    assert_eq!(v["object"], "response");
    assert_eq!(v["id"], "chatcmpl-xyz");
    assert_eq!(v["model"], "gpt-x");
    assert_eq!(v["created"], 1_700_000_000u64);
    assert_eq!(v["created_at"], 1_700_000_000u64);
    let output = v["output"].as_array().expect("output[]");
    assert_eq!(output.len(), 1);
    assert_eq!(output[0]["type"], "message");
    assert_eq!(output[0]["role"], "assistant");
    let content = output[0]["content"].as_array().expect("content[]");
    assert_eq!(content[0]["type"], "output_text");
    assert_eq!(content[0]["text"], "hello world");
}

#[test]
fn envelope_handles_no_choices() {
    let mut resp = sample_response();
    resp.choices.clear();
    let v = resp.to_responses_envelope();
    assert_eq!(v["object"], "response");
    assert!(v["output"].as_array().unwrap().is_empty());
}

#[test]
fn envelope_handles_null_content() {
    let mut resp = sample_response();
    resp.choices[0].message.content = None;
    let v = resp.to_responses_envelope();
    let content = v["output"][0]["content"].as_array().expect("content[]");
    assert!(content.is_empty());
}

#[test]
fn envelope_handles_tool_calls() {
    let mut resp = sample_response();
    resp.choices[0].message.content = None;
    resp.choices[0].message.tool_calls = Some(vec![serde_json::json!({
        "id": "call_999",
        "type": "function",
        "function": {
            "name": "get_weather",
            "arguments": "{\"city\":\"Madrid\"}"
        }
    })]);
    let v = resp.to_responses_envelope();
    let output = v["output"].as_array().expect("output[]");
    assert_eq!(output.len(), 1);
    assert_eq!(output[0]["type"], "function_call");
    assert_eq!(output[0]["call_id"], "call_999");
    assert_eq!(output[0]["name"], "get_weather");
    assert_eq!(output[0]["arguments"], "{\"city\":\"Madrid\"}");
}

#[test]
fn envelope_preserves_reasoning() {
    let mut resp = sample_response();
    resp.choices[0].message.extra.insert(
        "reasoning_content".to_string(),
        json!("Step 1: calculate. Step 2: solve."),
    );
    let v = resp.to_responses_envelope();
    let output = v["output"].as_array().expect("output[]");
    assert_eq!(output.len(), 2);
    assert_eq!(output[0]["type"], "reasoning");
    assert_eq!(output[0]["id"], "rs_chatcmpl-xyz");
    assert_eq!(output[0]["summary"], json!([]));
    assert_eq!(
        output[0]["content"][0]["text"],
        "Step 1: calculate. Step 2: solve."
    );
    assert_eq!(output[1]["type"], "message");
    assert_eq!(output[1]["role"], "assistant");
}
