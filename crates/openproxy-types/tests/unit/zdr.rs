use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};

use bytes::{Bytes, BytesMut};
use serde_json::json;

use super::*;
use crate::embeddings::{
    EmbeddingBatchItem, EmbeddingInput, EmbeddingObject, EmbeddingPart, EmbeddingRequest,
    EmbeddingResponse, EmbeddingUsage, EmbeddingVector,
};
use crate::images::{ImageData, ImageEditRequest, ImageGenerationRequest, ImageGenerationResponse};
use crate::{
    CancelReason, CoreError, OpenAIChoice, OpenAIMessage, OpenAIRequest, OpenAIResponse,
    ReasoningItem, ResponsesContent, ResponsesInputItem, ResponsesRequest,
};

#[test]
fn zeroize_string_clears_buffer() {
    let mut s = String::from("super-secret-prompt");
    zeroize_string(&mut s);
    assert!(s.is_empty());
}

#[test]
fn zeroize_vec_u8_clears_buffer() {
    let mut buf = b"sensitive-payload-bytes".to_vec();
    zeroize_vec_u8(&mut buf);
    assert!(buf.is_empty());
}

#[test]
fn zeroize_bytes_mut_clears_active_and_spare_capacity() {
    let mut buf = BytesMut::with_capacity(32);
    buf.extend_from_slice(b"secret-body-and-trailing-bytes!!");
    let cap = buf.capacity();
    // Shrink len so bytes 11..32 live in spare capacity before zeroization.
    buf.truncate(11);
    assert_eq!(buf.len(), 11);

    zeroize_bytes_mut(&mut buf);

    assert!(buf.is_empty());
    let spare = buf.spare_capacity_mut();
    assert_eq!(spare.len(), cap);
    for slot in spare {
        // SAFETY: `zeroize_bytes_mut` wrote `0u8` to both `0..len` and
        // `len..cap` before clearing, so every byte in `0..cap` is initialized.
        let byte = unsafe { slot.assume_init() };
        assert_eq!(byte, 0u8);
    }
}

#[test]
fn zeroize_bytes_if_unique_handles_unique_and_shared() {
    let mut unique = Bytes::from(b"unique-secret-buffer".to_vec());
    assert!(zeroize_bytes_if_unique(&mut unique));
    assert!(unique.is_empty());

    let mut shared = Bytes::from(b"shared-secret-buffer".to_vec());
    let clone = shared.clone();
    assert!(!zeroize_bytes_if_unique(&mut shared));
    assert!(shared.is_empty());
    assert_eq!(&clone[..], b"shared-secret-buffer");
}

#[test]
fn zeroize_json_map_and_string_maps_scrub_keys_and_values() {
    let mut jmap = serde_json::Map::new();
    jmap.insert(
        "secret_key".to_string(),
        json!({"inner_key": "inner_secret"}),
    );
    jmap.insert("other_key".to_string(), json!(["a", "b"]));
    zeroize_json_map(&mut jmap);
    assert!(jmap.is_empty());

    let mut btree = BTreeMap::new();
    btree.insert(
        "authorization".to_string(),
        "Bearer secret-token".to_string(),
    );
    btree.insert("x-user-secret".to_string(), "value-123".to_string());
    zeroize_btreemap_strings(&mut btree);
    assert!(btree.is_empty());

    let mut hmap = HashMap::new();
    hmap.insert("x-api-key".to_string(), "sk-secret".to_string());
    hmap.insert("cookie".to_string(), "session=abc".to_string());
    zeroize_hashmap_strings(&mut hmap);
    assert!(hmap.is_empty());
}

#[test]
fn zeroize_json_value_scrubs_nested_structures() {
    let mut val = json!({
        "prompt": "my secret",
        "nested": [
            {"text": "hidden", "count": 42, "ok": true},
            "another secret"
        ]
    });
    zeroize_json_value(&mut val);
    assert_eq!(val, json!({}));

    let mut scalar_str = json!("top-level secret");
    zeroize_json_value(&mut scalar_str);
    assert_eq!(scalar_str, json!(""));

    let mut scalar_num = json!(12345);
    zeroize_json_value(&mut scalar_num);
    assert!(scalar_num.is_null());

    let mut scalar_bool = json!(true);
    zeroize_json_value(&mut scalar_bool);
    assert!(scalar_bool.is_null());
}

#[test]
fn zeroize_openai_message_scrubs_all_payload_fields() {
    let mut extra = serde_json::Map::new();
    extra.insert(
        "reasoning_content".to_string(),
        json!("private chain of thought"),
    );
    let mut msg = OpenAIMessage {
        role: "assistant".to_string(),
        content: Some(json!([
            {"type": "text", "text": "secret reply"},
            {"type": "image_url", "image_url": {"url": "data:image/png;base64,AAAA"}}
        ])),
        name: Some("alice".to_string()),
        tool_call_id: Some("call_123".to_string()),
        tool_calls: Some(vec![json!({
            "id": "call_123",
            "function": {"name": "lookup", "arguments": "{\"ssn\":\"123-45-6789\"}"}
        })]),
        extra,
    };

    zeroize_openai_message(&mut msg);

    assert!(msg.role.is_empty());
    assert!(msg.content.is_none());
    assert!(msg.name.is_none());
    assert!(msg.tool_call_id.is_none());
    assert!(msg.tool_calls.is_none());
    assert!(msg.extra.is_empty());
}

#[test]
fn zeroize_openai_request_scrubs_messages_tools_and_extra() {
    let mut extra = serde_json::Map::new();
    extra.insert("metadata".to_string(), json!({"customer_secret": "xyz"}));
    let mut req = OpenAIRequest {
        model: "gpt-4o".to_string(),
        messages: vec![OpenAIMessage {
            role: "user".to_string(),
            content: Some(json!("confidential question")),
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extra: serde_json::Map::new(),
        }],
        stop: Some(vec!["STOP_SECRET".to_string()]),
        tools: Some(vec![
            json!({"type": "function", "function": {"name": "secret_tool"}}),
        ]),
        tool_choice: Some(json!({"type": "function", "function": {"name": "secret_tool"}})),
        user: Some("user-42".to_string()),
        extra,
        temperature: Some(0.5),
        max_tokens: Some(256),
        top_p: None,
        top_k: None,
        stream: false,
    };

    zeroize_openai_request(&mut req);

    assert!(req.messages.is_empty());
    assert!(req.stop.is_none());
    assert!(req.tools.is_none());
    assert!(req.tool_choice.is_none());
    assert!(req.user.is_none());
    assert!(req.extra.is_empty());
    assert_eq!(req.model, "gpt-4o");
}

#[test]
fn zeroize_openai_response_scrubs_choices() {
    let mut extra = serde_json::Map::new();
    extra.insert("reasoning".to_string(), json!("internal secret reasoning"));
    let mut resp = OpenAIResponse {
        id: "chatcmpl-123".to_string(),
        object: "chat.completion".to_string(),
        created: 1_700_000_000,
        model: "gpt-4o".to_string(),
        choices: vec![OpenAIChoice {
            index: 0,
            message: OpenAIMessage {
                role: "assistant".to_string(),
                content: Some(json!("sensitive model completion")),
                name: None,
                tool_call_id: None,
                tool_calls: None,
                extra,
            },
            finish_reason: Some("stop".to_string()),
        }],
        usage: None,
    };

    zeroize_openai_response(&mut resp);

    assert!(resp.choices.is_empty());
    assert_eq!(resp.model, "gpt-4o");
}

#[test]
fn zeroize_responses_request_scrubs_all_items_and_fields() {
    let mut reasoning_extra = serde_json::Map::new();
    reasoning_extra.insert("encrypted_content".to_string(), json!("enc_secret_blob"));
    let mut req_extra = serde_json::Map::new();
    req_extra.insert("metadata".to_string(), json!({"secret": "value"}));

    let mut req = ResponsesRequest {
        model: "o3-mini".to_string(),
        instructions: Some("top secret system instructions".to_string()),
        input: vec![
            ResponsesInputItem::Message {
                role: "user".to_string(),
                content: ResponsesContent::Plain("secret plain prompt".to_string()),
            },
            ResponsesInputItem::Message {
                role: "user".to_string(),
                content: ResponsesContent::Parts(vec![
                    json!({"type": "input_text", "text": "secret part text"}),
                ]),
            },
            ResponsesInputItem::FunctionCall {
                call_id: "call_1".to_string(),
                name: "secret_fn".to_string(),
                arguments: "{\"token\":\"abc\"}".to_string(),
            },
            ResponsesInputItem::FunctionCallOutput {
                call_id: "call_1".to_string(),
                output: "secret tool output".to_string(),
            },
            ResponsesInputItem::Reasoning(Box::new(ReasoningItem {
                id: Some("rs_123".to_string()),
                content: Some(json!([{"type": "reasoning_text", "text": "private thought"}])),
                summary: Some(json!([{"type": "summary_text", "text": "private summary"}])),
                extra: reasoning_extra,
            })),
            ResponsesInputItem::Unknown,
        ],
        tools: Some(vec![json!({"type": "function", "name": "secret_tool"})]),
        tool_choice: Some(json!("auto")),
        stream: true,
        max_output_tokens: Some(512),
        temperature: Some(0.2),
        top_p: None,
        previous_response_id: Some("resp_prev_999".to_string()),
        extra: req_extra,
    };

    zeroize_responses_request(&mut req);

    assert!(req.instructions.is_none());
    assert!(req.input.is_empty());
    assert!(req.tools.is_none());
    assert!(req.tool_choice.is_none());
    assert!(req.previous_response_id.is_none());
    assert!(req.extra.is_empty());
    assert_eq!(req.model, "o3-mini");
}

#[test]
fn zeroize_embedding_request_scrubs_all_input_variants() {
    let mut single = EmbeddingRequest {
        model: "text-embedding-3-small".to_string(),
        input: EmbeddingInput::Single("secret text".to_string()),
        encoding_format: None,
        dimensions: None,
        user: Some("user-1".to_string()),
    };
    zeroize_embedding_request(&mut single);
    assert_eq!(single.input, EmbeddingInput::Single(String::new()));
    assert!(single.user.is_none());

    let mut array = EmbeddingRequest {
        model: "text-embedding-3-small".to_string(),
        input: EmbeddingInput::from(vec!["secret one".to_string(), "secret two".to_string()]),
        encoding_format: None,
        dimensions: None,
        user: None,
    };
    zeroize_embedding_request(&mut array);
    assert!(array.input.is_empty());

    let mut tokens = EmbeddingRequest {
        model: "text-embedding-3-small".to_string(),
        input: EmbeddingInput::from(vec![101_u32, 202, 303]),
        encoding_format: None,
        dimensions: None,
        user: None,
    };
    zeroize_embedding_request(&mut tokens);
    assert_eq!(tokens.input, EmbeddingInput::from(vec![0_u32, 0, 0]));

    let mut token_arrays = EmbeddingRequest {
        model: "text-embedding-3-small".to_string(),
        input: EmbeddingInput::from(vec![vec![1_u32, 2], vec![3, 4]]),
        encoding_format: None,
        dimensions: None,
        user: None,
    };
    zeroize_embedding_request(&mut token_arrays);
    assert_eq!(
        token_arrays.input,
        EmbeddingInput::from(vec![vec![0_u32, 0], vec![0, 0]])
    );

    let mut parts = EmbeddingRequest {
        model: "multimodal-embed".to_string(),
        input: EmbeddingInput::from(vec![
            EmbeddingPart::Text {
                text: "secret caption".to_string(),
            },
            EmbeddingPart::Image {
                url: "data:image/png;base64,SECRET".to_string(),
            },
            EmbeddingPart::Audio {
                url: "data:audio/wav;base64,SECRET_AUDIO".to_string(),
            },
            EmbeddingPart::Video {
                url: "data:video/mp4;base64,SECRET_VIDEO".to_string(),
            },
        ]),
        encoding_format: None,
        dimensions: None,
        user: None,
    };
    zeroize_embedding_request(&mut parts);
    assert_eq!(
        parts.input,
        EmbeddingInput::from(vec![
            EmbeddingPart::Text {
                text: String::new(),
            },
            EmbeddingPart::Image { url: String::new() },
            EmbeddingPart::Audio { url: String::new() },
            EmbeddingPart::Video { url: String::new() },
        ])
    );

    let mut batch = EmbeddingRequest {
        model: "multimodal-embed".to_string(),
        input: EmbeddingInput::from(vec![EmbeddingBatchItem::from_parts(vec![
            EmbeddingPart::Text {
                text: "secret batch text".to_string(),
            },
            EmbeddingPart::Document {
                url: "data:application/pdf;base64,SECRET".to_string(),
            },
        ])]),
        encoding_format: None,
        dimensions: None,
        user: Some("batch-user".to_string()),
    };
    zeroize_embedding_request(&mut batch);
    assert_eq!(
        batch.input,
        EmbeddingInput::from(vec![EmbeddingBatchItem::from_parts(vec![
            EmbeddingPart::Text {
                text: String::new(),
            },
            EmbeddingPart::Document { url: String::new() },
        ])])
    );
    assert!(batch.user.is_none());
}

#[test]
fn zeroize_embedding_response_scrubs_float_and_base64_vectors() {
    let mut resp = EmbeddingResponse {
        object: "list".to_string(),
        data: vec![
            EmbeddingObject {
                object: "embedding".to_string(),
                embedding: EmbeddingVector::from(vec![0.125_f32, -0.5, 0.75]),
                index: 0,
            },
            EmbeddingObject {
                object: "embedding".to_string(),
                embedding: EmbeddingVector::Base64("AAAAsecretBase64Vector==".to_string()),
                index: 1,
            },
        ]
        .into_boxed_slice(),
        model: "text-embedding-3-small".to_string(),
        usage: EmbeddingUsage {
            prompt_tokens: 10,
            total_tokens: 10,
        },
    };

    zeroize_embedding_response(&mut resp);

    assert!(resp.data.is_empty());
    assert_eq!(resp.model, "text-embedding-3-small");
}

#[test]
fn zeroize_image_requests_and_response_scrub_sensitive_fields() {
    let mut gen_req = ImageGenerationRequest {
        prompt: "portrait of confidential subject".to_string(),
        model: "gpt-image-1".to_string(),
        n: Some(1),
        size: Some("1024x1024".to_string()),
        quality: None,
        response_format: None,
        output_format: None,
        output_compression: None,
        background: None,
        moderation: None,
        style: None,
        user: Some("user-99".to_string()),
        safety_identifier: Some("safety-id-99".to_string()),
        stream: None,
        partial_images: None,
        aspect_ratio: None,
        seed: None,
        negative_prompt: Some("secret negative prompt".to_string()),
        post_processing: None,
    };

    zeroize_image_generation_request(&mut gen_req);

    assert!(gen_req.prompt.is_empty());
    assert!(gen_req.negative_prompt.is_none());
    assert!(gen_req.user.is_none());
    assert!(gen_req.safety_identifier.is_none());
    assert_eq!(gen_req.model, "gpt-image-1");

    let mut edit_req = ImageEditRequest {
        prompt: Some("edit confidential photo".to_string()),
        model: "gpt-image-1".to_string(),
        user: Some("editor-user".to_string()),
        ..ImageEditRequest::default()
    };

    zeroize_image_edit_request(&mut edit_req);

    assert!(edit_req.prompt.is_none());
    assert!(edit_req.user.is_none());

    let mut gen_resp = ImageGenerationResponse {
        created: 1_700_000_000,
        data: vec![ImageData {
            url: Some("https://cdn.example/secret-image.png".to_string()),
            b64_json: Some("iVBORw0KGgoAAAANSUhEUgAAAA==".to_string()),
            revised_prompt: Some("detailed confidential revised prompt".to_string()),
        }]
        .into_boxed_slice(),
        usage: None,
        background: None,
        output_format: None,
        quality: None,
        size: None,
    };

    zeroize_image_generation_response(&mut gen_resp);

    assert!(gen_resp.data.is_empty());
}

#[test]
fn embedding_part_parse_errors_never_echo_payload() {
    let secret = "SECRET_PAYLOAD_NEVER_ECHO";
    let err = EmbeddingPart::from_value(&json!([secret])).unwrap_err();
    assert!(err.contains("array"));
    assert!(!err.contains(secret));

    let err_owned = EmbeddingPart::from_value_owned(json!([secret])).unwrap_err();
    assert!(err_owned.contains("array"));
    assert!(!err_owned.contains(secret));

    let batch_err = serde_json::from_value::<EmbeddingBatchItem>(json!({"secret": secret}))
        .unwrap_err()
        .to_string();
    assert!(batch_err.contains("object"));
    assert!(!batch_err.contains(secret));
}

#[test]
fn zdr_sanitized_error_summary_never_leaks_upstream_or_message_payloads() {
    let secret = "TOP_SECRET_USER_PROMPT_FRAGMENT_98765";

    let upstream = CoreError::upstream(
        400,
        "openai",
        "gpt-4o",
        format!("invalid prompt content: {secret}"),
    );
    let summary = zdr_sanitized_error_summary(&upstream);
    assert_eq!(summary, "zdr:upstream_http_400");
    assert!(!summary.contains(secret));
    assert!(!summary.contains("openai"));

    let masked = CoreError::MaskedUpstream {
        status: 502,
        message: Cow::Borrowed("upstream failed"),
        retry_after_ms: None,
    };
    assert_eq!(
        zdr_sanitized_error_summary(&masked),
        "zdr:upstream_http_502"
    );

    let parse_err = CoreError::Parse(format!("failed to parse: {secret}"));
    let parse_summary = zdr_sanitized_error_summary(&parse_err);
    assert_eq!(parse_summary, "zdr:parse_error_http_500");
    assert!(!parse_summary.contains(secret));

    let validation_err = CoreError::Validation(format!("bad input: {secret}"));
    let validation_summary = zdr_sanitized_error_summary(&validation_err);
    assert_eq!(validation_summary, "zdr:validation_http_400");
    assert!(!validation_summary.contains(secret));

    let cancelled = CoreError::Cancelled(CancelReason::ClientDisconnected);
    assert_eq!(
        zdr_sanitized_error_summary(&cancelled),
        "zdr:client_disconnected_http_499"
    );
}

#[test]
fn zdr_sanitized_error_summary_includes_safe_structured_metadata_without_leaking_messages() {
    let secret = "TOP_SECRET_USER_PROMPT_FRAGMENT_98765";

    let openai_json = format!(
        r#"{{"error":{{"type":"invalid_request_error","code":"context_length_exceeded","param":"max_tokens","message":"prompt rejected: {secret}"}}}}"#
    );
    let upstream_openai = CoreError::upstream(400, "openai", "gpt-4o", openai_json);
    let summary_openai = zdr_sanitized_error_summary(&upstream_openai);
    assert_eq!(
        summary_openai,
        "zdr:upstream_http_400 (type=invalid_request_error, code=context_length_exceeded, param=max_tokens)"
    );
    assert!(!summary_openai.contains(secret));
    assert!(!summary_openai.contains("openai"));

    let gemini_json = format!(
        r#"{{"error":{{"code":429,"status":"RESOURCE_EXHAUSTED","message":"quota hit for {secret}"}}}}"#
    );
    let upstream_gemini = CoreError::UpstreamError {
        status: 429,
        provider: "gemini".to_string(),
        model: "gemini-2.5-pro".to_string(),
        body: gemini_json,
        is_proxy_rotated: true,
        class: crate::UpstreamErrorClass::default(),
        is_hard_skip: false,
    };
    let summary_gemini = zdr_sanitized_error_summary(&upstream_gemini);
    assert_eq!(
        summary_gemini,
        "zdr:upstream_http_429 (code=429, status=RESOURCE_EXHAUSTED, proxy_rotated=true)"
    );
    assert!(!summary_gemini.contains(secret));

    // Unsafe tokens (spaces, secrets, overly long strings) are dropped silently.
    let unsafe_json = r#"{"error":{"type":"invalid request with spaces","code":"sk-1234567890abcdef","param":"ok_param","message":"secret body"}}"#;
    let upstream_unsafe = CoreError::upstream(400, "openai", "gpt-4o", unsafe_json);
    assert_eq!(
        zdr_sanitized_error_summary(&upstream_unsafe),
        "zdr:upstream_http_400 (param=ok_param)"
    );

    let rl = CoreError::RateLimited {
        provider: "anthropic".to_string(),
        retry_after_ms: 1500,
        is_proxy_rotated: true,
    };
    assert_eq!(
        zdr_sanitized_error_summary(&rl),
        "zdr:rate_limited_http_429 (retry_after_ms=1500, proxy_rotated=true)"
    );

    let timeout = CoreError::UpstreamTimeout {
        phase: "ttft".to_string(),
        ms: 30_000,
    };
    assert_eq!(
        zdr_sanitized_error_summary(&timeout),
        "zdr:upstream_timeout_http_504 (phase=ttft, ms=30000)"
    );
}
