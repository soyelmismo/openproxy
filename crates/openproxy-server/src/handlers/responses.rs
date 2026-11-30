//! `POST /v1/responses` — the Responses-protocol public entry point.
//!
//! Spec §3.3 contract: parse the JSON as a [`ResponsesRequest`], translate to
//! internal [`OpenAIRequest`](openproxy_types::OpenAIRequest) (the pipeline's
//! lingua franca), resolve the route through the same middlewares as
//! `/v1/chat/completions`, drive the standard [`Pipeline`] path and return a
//! Responses-shaped (not chat-completion-shaped) response.
//!
//! Full spec in `docs/specs/antigravity-gaps-p2.md` §3 (GAP-2).

use axum::{Router, extract::State, http::HeaderMap};

use crate::{
    disconnect::CancelWatch, error::ApiError, extractors::ValidatedToken,
    middleware::auth::ParsedChatRequest, middleware::routing::ResolvedRoute,
    services::PipelineRunner, state::AppState,
};

/// Same middleware stack as `chat_endpoint`: client_disconnect + rate_limit +
/// auth + routing. `auth_middleware` detects `/v1/responses` and translates the
/// Responses body into a `ParsedChatRequest` so routing resolves correctly.
pub fn router(state: &AppState) -> Router<AppState> {
    Router::new().route(
        "/responses",
        super::chat_endpoint(state, responses_completions),
    )
}

pub async fn responses_completions(
    State(state): State<AppState>,
    headers: HeaderMap,
    cancel_watch: Option<axum::Extension<CancelWatch>>,
    ValidatedToken(auth_token): ValidatedToken,
    axum::Extension(parsed_req): axum::Extension<ParsedChatRequest>,
    axum::Extension(resolved_route): axum::Extension<ResolvedRoute>,
) -> Result<axum::response::Response, ApiError> {
    let (pipeline, prepared) = PipelineRunner::prepare_from_handler(
        crate::services::pipeline_runner::PrepareFromHandlerParams {
            state: &state,
            headers: &headers,
            cancel_watch,
            auth_token,
            resolved_route,
            raw_request_body: parsed_req.bytes,
            endpoint_kind: openproxy_types::EndpointKind::Chat,
        },
    );

    if prepared.req.openai_request.stream {
        let model = prepared.req.openai_request.model.clone();
        let request_id = prepared.req.request_id;
        let merged = PipelineRunner::spawn_streaming_bridge(
            pipeline,
            prepared.req,
            prepared.done_tx,
            prepared.stream_rx,
            openproxy_types::TargetFormat::Responses,
        );

        let sse_stream = openproxy_pipeline::translation::OpenAIToResponsesSseStream::new(
            merged,
            format!("resp_{request_id}"),
            model,
        );

        return Ok(super::chat::into_coalesced_sse_response(sse_stream));
    }
    crate::handlers::chat::handle_sync_response_responses(pipeline, prepared.req, prepared.done_tx)
        .await
}

#[cfg(test)]
mod tests {
    use openproxy_types::{ResponsesContent, ResponsesInputItem, ResponsesRequest};
    use serde_json::json;

    fn make_req(inst: Option<&str>, input: Vec<ResponsesInputItem>) -> ResponsesRequest {
        ResponsesRequest {
            model: "gpt-x".into(),
            instructions: inst.map(|s| s.to_string()),
            input,
            tools: None,
            tool_choice: None,
            stream: false,
            max_output_tokens: None,
            temperature: None,
            top_p: None,
            previous_response_id: None,
            extra: serde_json::Map::new(),
        }
    }

    #[test]
    fn test_responses_translation_and_instructions() {
        // One message
        let r1 = make_req(
            None,
            vec![ResponsesInputItem::Message {
                role: "user".into(),
                content: ResponsesContent::Plain("hi".into()),
            }],
        );
        let o1 = crate::middleware::auth::translate_responses_to_openai(&r1);
        assert_eq!(o1.model, "gpt-x");
        assert_eq!(o1.messages[0].role, "user");
        assert_eq!(
            o1.messages[0].content.as_ref().and_then(|v| v.as_str()),
            Some("hi")
        );

        // Function call output
        let r2 = make_req(
            None,
            vec![ResponsesInputItem::FunctionCallOutput {
                call_id: "c1".into(),
                output: "pong".into(),
            }],
        );
        let o2 = crate::middleware::auth::translate_responses_to_openai(&r2);
        assert_eq!(o2.messages[0].role, "tool");
        assert_eq!(
            o2.messages[0].content.as_ref().and_then(|v| v.as_str()),
            Some("pong")
        );
        assert_eq!(o2.messages[0].tool_call_id.as_deref(), Some("c1"));

        // Instructions prepending & empty instruction
        let r3 = make_req(
            Some("be brief"),
            vec![ResponsesInputItem::Message {
                role: "user".into(),
                content: ResponsesContent::Plain("hi".into()),
            }],
        );
        let o3 = crate::middleware::auth::translate_responses_to_openai(&r3);
        assert_eq!(o3.messages.len(), 2);
        assert_eq!(o3.messages[0].role, "system");
        assert_eq!(
            o3.messages[0].content.as_ref().and_then(|v| v.as_str()),
            Some("be brief")
        );

        let r4 = make_req(
            Some(""),
            vec![ResponsesInputItem::Message {
                role: "user".into(),
                content: ResponsesContent::Plain("hi".into()),
            }],
        );
        assert_eq!(
            crate::middleware::auth::translate_responses_to_openai(&r4)
                .messages
                .len(),
            1
        );

        // Function call assistant mapping
        let r5 = make_req(
            None,
            vec![ResponsesInputItem::FunctionCall {
                call_id: "call_abc".into(),
                name: "get_weather".into(),
                arguments: r#"{"city":"NYC"}"#.into(),
            }],
        );
        let o5 = crate::middleware::auth::translate_responses_to_openai(&r5);
        assert_eq!(o5.messages[0].role, "assistant");

        // Reasoning object normalized to reasoning_effort
        let mut r6 = make_req(
            None,
            vec![ResponsesInputItem::Message {
                role: "user".into(),
                content: ResponsesContent::Plain("hi".into()),
            }],
        );
        r6.extra.insert(
            "reasoning".to_string(),
            json!({
                "effort": "low"
            }),
        );
        let o6 = crate::middleware::auth::translate_responses_to_openai(&r6);
        assert!(o6.extra.get("reasoning").is_none());
        assert_eq!(
            o6.extra.get("reasoning_effort").and_then(|v| v.as_str()),
            Some("low")
        );
        let tc = o5.messages[0].tool_calls.as_ref().unwrap();
        assert_eq!(tc[0]["id"], "call_abc");
        assert_eq!(tc[0]["function"]["name"], "get_weather");
    }

    #[test]
    fn test_responses_payload_deserialization_and_forwarding() {
        let p1 = json!({"model": "gpt-x", "input": []});
        let req1: ResponsesRequest = serde_json::from_value(p1).unwrap();
        assert_eq!(req1.model, "gpt-x");
        assert!(req1.input.is_empty());
        assert!(!req1.stream);

        assert!(serde_json::from_value::<ResponsesRequest>(json!({"input": []})).is_err());
        assert!(
            serde_json::from_value::<ResponsesRequest>(
                json!({"model": "gpt-x", "input": [], "previous_response_id": 12345})
            )
            .is_err()
        );

        let p2 = json!({"model": "gpt-x", "input": [], "stream": true, "previous_response_id": "not-a-uuid-!!!@#$%"});
        let req2: ResponsesRequest = serde_json::from_value(p2).unwrap();
        assert!(req2.stream);
        assert_eq!(
            req2.previous_response_id.as_deref(),
            Some("not-a-uuid-!!!@#$%")
        );
        assert!(crate::middleware::auth::translate_responses_to_openai(&req2).stream);
    }

    #[test]
    fn test_responses_adversarial_items_and_ordering() {
        // Unknown items dropped
        let p_unk = json!({"model": "gpt-x", "input": [{"type": "reasoning"}, {"type": "image_generation"}, {"type": "weird"}]});
        let req_unk: ResponsesRequest = serde_json::from_value(p_unk).unwrap();
        assert!(
            crate::middleware::auth::translate_responses_to_openai(&req_unk)
                .messages
                .is_empty()
        );

        // Parts content preserved
        let p_parts = json!({"model": "gpt-x", "input": [{"type": "message", "role": "user", "content": [{"type": "input_text", "text": "hello"}, {"type": "input_image", "url": "https://example.com/img.png"}]}]});
        let req_parts: ResponsesRequest = serde_json::from_value(p_parts).unwrap();
        let o_parts = crate::middleware::auth::translate_responses_to_openai(&req_parts);
        assert_eq!(
            o_parts.messages[0]
                .content
                .as_ref()
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            2
        );

        // Mixed types preserve order
        let p_mix = json!({
            "model": "gpt-x",
            "input": [
                {"type": "message", "role": "user", "content": "q1"},
                {"type": "function_call", "call_id": "c1", "name": "fn1", "arguments": "{}"},
                {"type": "function_call_output", "call_id": "c1", "output": "a1"},
                {"type": "message", "role": "user", "content": "q2"}
            ]
        });
        let req_mix: ResponsesRequest = serde_json::from_value(p_mix).unwrap();
        let o_mix = crate::middleware::auth::translate_responses_to_openai(&req_mix);
        let roles: Vec<_> = o_mix.messages.iter().map(|m| m.role.as_str()).collect();
        assert_eq!(roles, ["user", "assistant", "tool", "user"]);

        // Duplicate call outputs
        let r_dup = make_req(
            None,
            vec![
                ResponsesInputItem::FunctionCall {
                    call_id: "c1".into(),
                    name: "do".into(),
                    arguments: "{}".into(),
                },
                ResponsesInputItem::FunctionCallOutput {
                    call_id: "c1".into(),
                    output: "1".into(),
                },
                ResponsesInputItem::FunctionCallOutput {
                    call_id: "c1".into(),
                    output: "2".into(),
                },
            ],
        );
        let o_dup = crate::middleware::auth::translate_responses_to_openai(&r_dup);
        assert_eq!(o_dup.messages.len(), 3);

        // Orphan call output
        let r_orph = make_req(
            None,
            vec![ResponsesInputItem::FunctionCallOutput {
                call_id: "orphan".into(),
                output: "res".into(),
            }],
        );
        assert_eq!(
            crate::middleware::auth::translate_responses_to_openai(&r_orph).messages[0]
                .tool_call_id
                .as_deref(),
            Some("orphan")
        );

        // Long instructions
        let big = "A".repeat(100_000);
        let r_big = make_req(Some(&big), vec![]);
        assert_eq!(
            crate::middleware::auth::translate_responses_to_openai(&r_big).messages[0]
                .content
                .as_ref()
                .unwrap()
                .as_str()
                .unwrap()
                .len(),
            100_000
        );

        // Large input count
        let input: Vec<_> = (0..1000)
            .map(|i| json!({"type": "message", "role": "user", "content": format!("msg {i}")}))
            .collect();
        let req_large: ResponsesRequest =
            serde_json::from_value(json!({"model": "gpt-x", "input": input})).unwrap();
        assert_eq!(
            crate::middleware::auth::translate_responses_to_openai(&req_large)
                .messages
                .len(),
            1000
        );
    }

    #[test]
    fn test_deepseek_harness_translation_and_tool_normalization() {
        let p = json!({
            "model": "nerd",
            "input": [
                {
                    "role": "system",
                    "content": "Create a concise title."
                },
                {
                    "role": "user",
                    "content": [{"type": "input_text", "text": "hello world"}]
                }
            ],
            "tools": [
                {
                    "type": "function",
                    "name": "exec_cmd",
                    "description": "run a shell command",
                    "parameters": {"type": "object", "properties": {"cmd": {"type": "string"}}}
                }
            ],
            "stream": true,
            "max_output_tokens": 128,
            "prompt_cache_key": "sess-xyz"
        });

        let req: ResponsesRequest = serde_json::from_value(p).unwrap();
        let openai_req = crate::middleware::auth::translate_responses_to_openai(&req);

        assert_eq!(openai_req.model, "nerd");
        assert_eq!(openai_req.max_tokens, Some(128));
        assert!(openai_req.stream);
        assert_eq!(openai_req.messages.len(), 2);
        assert_eq!(openai_req.messages[0].role, "system");
        assert_eq!(
            openai_req.messages[0].content,
            Some(json!("Create a concise title."))
        );
        assert_eq!(openai_req.messages[1].role, "user");
        assert_eq!(openai_req.messages[1].content, Some(json!("hello world")));

        // Verify tools normalized to nested function
        let tools = openai_req.tools.expect("tools present");
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["type"], "function");
        assert_eq!(tools[0]["function"]["name"], "exec_cmd");
        assert_eq!(tools[0]["function"]["description"], "run a shell command");
        assert!(tools[0]["function"]["parameters"].is_object());

        // Verify extra fields cleaned
        assert!(!openai_req.extra.contains_key("input"));
        assert!(!openai_req.extra.contains_key("max_output_tokens"));
        assert_eq!(
            openai_req.extra.get("prompt_cache_key"),
            Some(&json!("sess-xyz"))
        );
    }

    #[test]
    fn test_responses_reasoning_multi_turn_preservation() {
        let p = json!({
            "model": "gpt-5",
            "input": [
                {
                    "type": "message",
                    "role": "user",
                    "content": "Solve 2+2"
                },
                {
                    "type": "reasoning",
                    "content": [
                        { "type": "reasoning_text", "text": "2+2 is 4" }
                    ],
                    "summary": []
                },
                {
                    "type": "message",
                    "role": "assistant",
                    "content": "4"
                },
                {
                    "type": "message",
                    "role": "user",
                    "content": "Now + 1"
                }
            ]
        });

        let req: ResponsesRequest = serde_json::from_value(p).unwrap();
        let openai_req = crate::middleware::auth::translate_responses_to_openai(&req);
        assert_eq!(openai_req.messages.len(), 3);
        assert_eq!(openai_req.messages[0].role, "user");
        assert_eq!(openai_req.messages[1].role, "assistant");
        assert_eq!(
            openai_req.messages[1]
                .extra
                .get("reasoning_content")
                .and_then(|v| v.as_str()),
            Some("2+2 is 4")
        );
        assert_eq!(openai_req.messages[2].role, "user");
    }

    #[test]
    fn test_responses_reasoning_forward_attachment_consecutive_assistants() {
        let p = json!({
            "model": "gpt-5",
            "instructions": "Be accurate and concise.",
            "input": [
                {
                    "type": "message",
                    "role": "assistant",
                    "content": [{ "type": "output_text", "text": "Prior turn answer" }]
                },
                {
                    "type": "reasoning",
                    "content": [
                        { "type": "reasoning_text", "text": "Thinking for turn 2" }
                    ],
                    "summary": []
                },
                {
                    "type": "message",
                    "role": "assistant",
                    "content": "Turn 2 answer"
                }
            ]
        });

        let req: ResponsesRequest = serde_json::from_value(p).unwrap();
        let openai_req = crate::middleware::auth::translate_responses_to_openai(&req);
        // Instructions + assistant 1 + assistant 2
        assert_eq!(openai_req.messages.len(), 3);
        assert_eq!(openai_req.messages[0].role, "system");
        assert_eq!(
            openai_req.messages[0].content,
            Some(json!("Be accurate and concise."))
        );
        // Assistant 1 content flattened to plain string
        assert_eq!(openai_req.messages[1].role, "assistant");
        assert_eq!(
            openai_req.messages[1].content,
            Some(json!("Prior turn answer"))
        );
        assert!(
            !openai_req.messages[1]
                .extra
                .contains_key("reasoning_content")
        );
        // Assistant 2 got the forward-attached reasoning
        assert_eq!(openai_req.messages[2].role, "assistant");
        assert_eq!(
            openai_req.messages[2]
                .extra
                .get("reasoning_content")
                .and_then(|v| v.as_str()),
            Some("Thinking for turn 2")
        );
        // Extra preserved instructions
        assert_eq!(
            openai_req
                .extra
                .get("instructions")
                .and_then(|v| v.as_str()),
            Some("Be accurate and concise.")
        );
    }

    #[test]
    fn test_responses_encrypted_reasoning_preservation() {
        let p = json!({
            "model": "muse-spark-1.3-contributor-free",
            "input": [
                {
                    "type": "reasoning",
                    "id": "rs_enc123",
                    "encrypted_content": "gAAAAABencryptedToken123",
                    "summary": [{ "type": "summary_text", "text": "Plan: read file" }]
                },
                {
                    "type": "function_call",
                    "call_id": "call_1",
                    "name": "read",
                    "arguments": "{\"path\":\"README.md\"}"
                },
                {
                    "type": "function_call_output",
                    "call_id": "call_1",
                    "output": "# Title\nContents"
                }
            ]
        });

        let req: ResponsesRequest = serde_json::from_value(p).unwrap();
        let openai_req = crate::middleware::auth::translate_responses_to_openai(&req);

        assert_eq!(openai_req.messages.len(), 2);
        let asst_msg = &openai_req.messages[0];
        assert_eq!(asst_msg.role, "assistant");
        assert_eq!(
            asst_msg.extra.get("reasoning_id").and_then(|v| v.as_str()),
            Some("rs_enc123")
        );
        assert_eq!(
            asst_msg
                .extra
                .get("reasoning_encrypted_content")
                .and_then(|v| v.as_str()),
            Some("gAAAAABencryptedToken123")
        );
        assert_eq!(
            asst_msg
                .extra
                .get("reasoning_content")
                .and_then(|v| v.as_str()),
            Some("Plan: read file")
        );
    }

    #[test]
    fn translate_responses_text_format_to_openai_response_format() {
        let p_schema = json!({
            "model": "gpt-5",
            "input": "hello",
            "text": {
                "format": {
                    "type": "json_schema",
                    "name": "result",
                    "strict": true,
                    "schema": {
                        "type": "object",
                        "properties": { "value": { "type": "string" } }
                    }
                }
            }
        });
        let req_schema: ResponsesRequest = serde_json::from_value(p_schema).unwrap();
        let openai_schema = crate::middleware::auth::translate_responses_to_openai(&req_schema);
        assert_eq!(
            openai_schema.extra.get("response_format"),
            Some(&json!({
                "type": "json_schema",
                "json_schema": {
                    "name": "result",
                    "strict": true,
                    "schema": {
                        "type": "object",
                        "properties": { "value": { "type": "string" } }
                    }
                }
            }))
        );
        assert!(openai_schema.extra.get("text").is_none());

        let p_obj = json!({
            "model": "gpt-5",
            "input": "hello",
            "text": {
                "format": { "type": "json_object" },
                "verbosity": "low"
            }
        });
        let req_obj: ResponsesRequest = serde_json::from_value(p_obj).unwrap();
        let openai_obj = crate::middleware::auth::translate_responses_to_openai(&req_obj);
        assert_eq!(
            openai_obj.extra.get("response_format"),
            Some(&json!({ "type": "json_object" }))
        );
        assert_eq!(
            openai_obj.extra.get("text"),
            Some(&json!({ "verbosity": "low" }))
        );
    }
}
