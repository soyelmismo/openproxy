//! Zero Data Retention (ZDR) memory zeroization and error sanitization utilities.
//!
//! When an API key has ZDR enabled, in-memory request/response payloads are
//! scrubbed via [`zeroize::Zeroize`] before being dropped, and any persisted
//! error metadata is reduced to HTTP status and static error category only.

use std::collections::{BTreeMap, HashMap};

use zeroize::Zeroize;

/// Overwrites the underlying bytes of `s` with zeros and clears it.
#[inline]
pub fn zeroize_string(s: &mut String) {
    s.zeroize();
}

/// Overwrites the underlying bytes of `buf` with zeros and clears it.
#[inline]
pub fn zeroize_vec_u8(buf: &mut Vec<u8>) {
    buf.zeroize();
}

/// Overwrites both the initialized bytes (`0..len`) and spare capacity
/// (`len..capacity`) of `buf` with zeros, then clears it.
#[inline]
pub fn zeroize_bytes_mut(buf: &mut bytes::BytesMut) {
    zeroize::Zeroize::zeroize(buf.as_mut());
    zeroize::Zeroize::zeroize(buf.spare_capacity_mut());
    buf.clear();
}

/// Takes `bytes` and, when this handle is the unique owner of the backing
/// buffer, zeroizes and clears its contents before dropping.
///
/// Returns `true` if the buffer was uniquely owned and zeroized, or `false`
/// if other clones still reference it.
#[inline]
pub fn zeroize_bytes_if_unique(bytes: &mut bytes::Bytes) -> bool {
    let owned = std::mem::take(bytes);
    if let Ok(mut bm) = owned.try_into_mut() {
        zeroize_bytes_mut(&mut bm);
        true
    } else {
        false
    }
}

/// Consumes all entries of a JSON object map, zeroizing both keys and values.
pub fn zeroize_json_map(map: &mut serde_json::Map<String, serde_json::Value>) {
    for (mut k, mut v) in std::mem::take(map) {
        k.zeroize();
        zeroize_json_value(&mut v);
    }
}

/// Consumes all entries of a [`BTreeMap`] of strings, zeroizing both keys and values.
pub fn zeroize_btreemap_strings(map: &mut BTreeMap<String, String>) {
    for (mut k, mut v) in std::mem::take(map) {
        k.zeroize();
        v.zeroize();
    }
}

/// Consumes all entries of a [`HashMap`] of strings, zeroizing both keys and values.
pub fn zeroize_hashmap_strings(map: &mut HashMap<String, String>) {
    for (mut k, mut v) in std::mem::take(map) {
        k.zeroize();
        v.zeroize();
    }
}

/// Recursively zeroizes all string keys and values inside a JSON tree, clears
/// arrays and objects, and resets primitive scalars to [`serde_json::Value::Null`].
pub fn zeroize_json_value(val: &mut serde_json::Value) {
    match val {
        serde_json::Value::String(s) => s.zeroize(),
        serde_json::Value::Array(arr) => {
            for item in &mut *arr {
                zeroize_json_value(item);
            }
            arr.clear();
        }
        serde_json::Value::Object(map) => zeroize_json_map(map),
        serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::Number(_) => {
            *val = serde_json::Value::Null;
        }
    }
}

#[inline]
fn zeroize_opt_string(opt: &mut Option<String>) {
    if let Some(mut s) = opt.take() {
        s.zeroize();
    }
}

/// Zeroizes all payload-bearing fields of an [`crate::OpenAIMessage`]
/// including role, text/multimodal content, name, tool call identifiers,
/// tool call arguments, and flattened extension fields (such as reasoning or
/// thinking blocks).
pub fn zeroize_openai_message(msg: &mut crate::OpenAIMessage) {
    msg.role.zeroize();
    if let Some(mut content) = msg.content.take() {
        zeroize_json_value(&mut content);
    }
    zeroize_opt_string(&mut msg.name);
    zeroize_opt_string(&mut msg.tool_call_id);
    if let Some(mut calls) = msg.tool_calls.take() {
        for call in &mut calls {
            zeroize_json_value(call);
        }
        calls.clear();
    }
    zeroize_json_map(&mut msg.extra);
}

/// Zeroizes all user payload fields of an [`crate::OpenAIRequest`]
/// (`messages`, `stop`, `tools`, `tool_choice`, `user`, and `extra`).
pub fn zeroize_openai_request(req: &mut crate::OpenAIRequest) {
    for msg in &mut req.messages {
        zeroize_openai_message(msg);
    }
    req.messages.clear();
    if let Some(mut stops) = req.stop.take() {
        for s in &mut stops {
            s.zeroize();
        }
        stops.clear();
    }
    if let Some(mut tools) = req.tools.take() {
        for tool in &mut tools {
            zeroize_json_value(tool);
        }
        tools.clear();
    }
    if let Some(mut tool_choice) = req.tool_choice.take() {
        zeroize_json_value(&mut tool_choice);
    }
    zeroize_opt_string(&mut req.user);
    zeroize_json_map(&mut req.extra);
}

/// Zeroizes all completion choice payloads of an [`crate::OpenAIResponse`]
/// while leaving analytics metadata (`model`, `usage`) intact.
pub fn zeroize_openai_response(resp: &mut crate::OpenAIResponse) {
    for choice in &mut resp.choices {
        zeroize_openai_message(&mut choice.message);
        zeroize_opt_string(&mut choice.finish_reason);
    }
    resp.choices.clear();
}

/// Zeroizes all user payload fields of a [`crate::ResponsesRequest`]
/// (`instructions`, `input` items, `tools`, `tool_choice`,
/// `previous_response_id`, and `extra`).
pub fn zeroize_responses_request(req: &mut crate::ResponsesRequest) {
    zeroize_opt_string(&mut req.instructions);
    for item in &mut req.input {
        match item {
            crate::ResponsesInputItem::Message { role, content } => {
                role.zeroize();
                match content {
                    crate::ResponsesContent::Plain(s) => s.zeroize(),
                    crate::ResponsesContent::Parts(parts) => {
                        for part in &mut *parts {
                            zeroize_json_value(part);
                        }
                        parts.clear();
                    }
                }
            }
            crate::ResponsesInputItem::FunctionCall {
                call_id,
                name,
                arguments,
            } => {
                call_id.zeroize();
                name.zeroize();
                arguments.zeroize();
            }
            crate::ResponsesInputItem::FunctionCallOutput { call_id, output } => {
                call_id.zeroize();
                output.zeroize();
            }
            crate::ResponsesInputItem::Reasoning(reasoning) => {
                zeroize_opt_string(&mut reasoning.id);
                if let Some(mut content) = reasoning.content.take() {
                    zeroize_json_value(&mut content);
                }
                if let Some(mut summary) = reasoning.summary.take() {
                    zeroize_json_value(&mut summary);
                }
                zeroize_json_map(&mut reasoning.extra);
            }
            crate::ResponsesInputItem::Unknown => {}
        }
    }
    req.input.clear();
    if let Some(mut tools) = req.tools.take() {
        for tool in &mut tools {
            zeroize_json_value(tool);
        }
        tools.clear();
    }
    if let Some(mut tool_choice) = req.tool_choice.take() {
        zeroize_json_value(&mut tool_choice);
    }
    zeroize_opt_string(&mut req.previous_response_id);
    zeroize_json_map(&mut req.extra);
}

fn zeroize_embedding_part(part: &mut crate::embeddings::EmbeddingPart) {
    match part {
        crate::embeddings::EmbeddingPart::Text { text } => text.zeroize(),
        crate::embeddings::EmbeddingPart::Image { url }
        | crate::embeddings::EmbeddingPart::Audio { url }
        | crate::embeddings::EmbeddingPart::Video { url }
        | crate::embeddings::EmbeddingPart::Document { url } => url.zeroize(),
    }
}

/// Zeroizes all input data (strings, token arrays, multimodal parts) and
/// caller identifiers on an [`crate::embeddings::EmbeddingRequest`].
pub fn zeroize_embedding_request(req: &mut crate::embeddings::EmbeddingRequest) {
    match &mut req.input {
        crate::embeddings::EmbeddingInput::Single(s) => s.zeroize(),
        crate::embeddings::EmbeddingInput::Array(arr) => {
            for s in &mut **arr {
                s.zeroize();
            }
        }
        crate::embeddings::EmbeddingInput::Tokens(tokens) => tokens.as_mut().zeroize(),
        crate::embeddings::EmbeddingInput::TokenArrays(batches) => {
            for batch in &mut **batches {
                batch.as_mut().zeroize();
            }
        }
        crate::embeddings::EmbeddingInput::Parts(parts) => {
            for part in &mut **parts {
                zeroize_embedding_part(part);
            }
        }
        crate::embeddings::EmbeddingInput::PartArrays(batches) => {
            for item in &mut **batches {
                for part in item.parts_mut() {
                    zeroize_embedding_part(part);
                }
            }
        }
    }
    zeroize_opt_string(&mut req.user);
}

/// Zeroizes all embedding vectors (`Floats` and `Base64`) on an
/// [`crate::EmbeddingResponse`] and clears `data`.
pub fn zeroize_embedding_response(resp: &mut crate::EmbeddingResponse) {
    for obj in &mut *resp.data {
        match &mut obj.embedding {
            crate::embeddings::EmbeddingVector::Floats(floats) => floats.as_mut().zeroize(),
            crate::embeddings::EmbeddingVector::Base64(b64) => zeroize_string(b64),
        }
    }
    resp.data = Box::new([]);
}

/// Zeroizes prompt, negative prompt, and user identifiers on an
/// [`crate::images::ImageGenerationRequest`].
pub fn zeroize_image_generation_request(req: &mut crate::images::ImageGenerationRequest) {
    req.prompt.zeroize();
    zeroize_opt_string(&mut req.negative_prompt);
    zeroize_opt_string(&mut req.user);
    zeroize_opt_string(&mut req.safety_identifier);
}

/// Zeroizes prompt and user identifier on an [`crate::ImageEditRequest`].
pub fn zeroize_image_edit_request(req: &mut crate::ImageEditRequest) {
    zeroize_opt_string(&mut req.prompt);
    zeroize_opt_string(&mut req.user);
}

/// Zeroizes generated image payloads (`url`, `b64_json`, `revised_prompt`) on
/// an [`crate::ImageGenerationResponse`] and clears `data`.
pub fn zeroize_image_generation_response(resp: &mut crate::ImageGenerationResponse) {
    for item in &mut *resp.data {
        zeroize_opt_string(&mut item.url);
        zeroize_opt_string(&mut item.b64_json);
        zeroize_opt_string(&mut item.revised_prompt);
    }
    resp.data = Box::new([]);
}

/// Returns a metadata-only error summary safe to record under ZDR.
///
/// Only includes HTTP status codes and static error categories — never
/// upstream response bodies, provider strings, or free-form messages that
/// could reflect user prompts or model responses.
#[must_use]
pub fn zdr_sanitized_error_summary(err: &crate::CoreError) -> String {
    match err {
        crate::CoreError::UpstreamError { status, .. }
        | crate::CoreError::MaskedUpstream { status, .. } => {
            format!("zdr:upstream_http_{status}")
        }
        other => {
            let code = other.code();
            let status = other.http_status();
            format!("zdr:{code}_http_{status}")
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/zdr.rs"]
mod tests;
