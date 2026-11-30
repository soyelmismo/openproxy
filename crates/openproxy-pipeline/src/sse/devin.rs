//! Devin Connect-RPC frame → OpenAI chunk translation.
//!
//! Devin upstream frames are length-prefixed protobuf envelopes, not SSE
//! lines. The stream pipeline hands each decoded frame here through
//! `ChunkEvent::Data(flag || payload)`; this module owns the pure
//! `DevinFrame` → [`UpstreamSseChunk`] mapping plus the unary fold used when
//! the client asked for a non-streaming response.

use crate::sse::{MAX_TOOL_CALLS, UpstreamSseChunk};
use crate::translation::OpenAIUsage;
use openproxy_adapters::adapters::devin::wire;
use openproxy_types::error::CoreError;
use openproxy_types::{OpenAIChoice, OpenAIMessage, OpenAIResponse};
use serde_json::{Value, json};

/// Connect end-of-stream trailer flag. Compressed frames keep bit 0 set, so
/// EOS detection is a mask test, not an equality check.
const CONNECT_END_STREAM_MASK: u8 = 0x02;

/// Assigns (or reuses) the OpenAI tool-call `index` for a Devin tool-call id.
/// Returns `Some((index, first_seen))`, or `None` once [`MAX_TOOL_CALLS`] is reached.
fn devin_tool_index(state: &mut DevinStreamState, id: &str) -> Option<(u32, bool)> {
    if !id.is_empty() {
        if let Some(&index) = state.tool_index_by_id.get(id) {
            state.active_tool_index = Some(index);
            return Some((index, false));
        }
        if state.tool_index_by_id.len() >= MAX_TOOL_CALLS {
            return None;
        }
        let index = state.next_tool_index;
        state.next_tool_index += 1;
        state.tool_index_by_id.insert(id.to_string(), index);
        state.active_tool_index = Some(index);
        return Some((index, true));
    }
    if let Some(index) = state.active_tool_index {
        return Some((index, false));
    }
    if (state.next_tool_index as usize) >= MAX_TOOL_CALLS {
        return None;
    }
    let index = state.next_tool_index;
    state.next_tool_index += 1;
    state.active_tool_index = Some(index);
    Some((index, true))
}

/// Argument fragment carried by a delta: `invalid_json_str` holds the raw
/// payload when upstream could not parse the call arguments as JSON.
fn devin_tool_call_args(tc: &wire::DevinToolCallDelta) -> &str {
    if tc.arguments.is_empty() {
        &tc.invalid_json_str
    } else {
        &tc.arguments
    }
}

/// Per-request Devin stream state. Tool-call deltas reference the call by id
/// and OpenAI deltas need a stable `index`, so ids get sequential indices in
/// arrival order. `last_stop_reason`/`saw_tool_calls` feed the terminal
/// chunk's `finish_reason` because the EOS trailer itself carries no stop
/// reason.
#[derive(Default)]
pub(crate) struct DevinStreamState {
    pub tool_index_by_id: std::collections::HashMap<String, u32>,
    pub next_tool_index: u32,
    /// Index of the call the next id-less delta continues. Follows the slot
    /// the last delta landed on, matching upstream's `lastBuilderIdx`.
    pub active_tool_index: Option<u32>,
    pub last_stop_reason: u64,
    pub saw_tool_calls: bool,
}

/// Maps Devin stop reasons (upstream enum ints) to OpenAI finish reasons:
/// 1 (INCOMPLETE) and 3 (MAX_TOKENS) → `length`, 11 (CONTENT_FILTER) →
/// `content_filter`, otherwise `tool_calls` when the stream emitted calls or
/// `stop`.
pub(crate) fn devin_finish_reason(stop_reason: u64, saw_tool_calls: bool) -> &'static str {
    match stop_reason {
        1 | 3 => "length",
        11 => "content_filter",
        _ if saw_tool_calls => "tool_calls",
        _ => "stop",
    }
}

fn devin_usage_to_openai(u: &wire::DevinUsage) -> OpenAIUsage {
    let cached = u.cached_tokens.clamp(0, i64::from(u32::MAX)) as u32;
    let prompt =
        (u.prompt_tokens.saturating_add(u.cached_tokens)).clamp(0, i64::from(u32::MAX)) as u32;
    let completion = u.completion_tokens.clamp(0, i64::from(u32::MAX)) as u32;
    OpenAIUsage {
        prompt_tokens: prompt,
        completion_tokens: completion,
        total_tokens: prompt.saturating_add(completion),
        prompt_tokens_details: (cached > 0).then_some(openproxy_types::PromptTokensDetails {
            cached_tokens: Some(cached),
        }),
    }
}

fn devin_frame_usage_presence(frame: &wire::DevinFrame) -> openproxy_types::UsagePresence {
    // Devin frames are protobuf, not JSON: the decoder gives concrete i64
    // fields, so the wire cannot distinguish an omitted field from a zero.
    // Presence is therefore object-level (a usage frame arrived) and `total`
    // is never claimed because `devin_usage_to_openai` synthesizes it.
    if frame.usage.is_some() || frame.dim_found {
        openproxy_types::UsagePresence {
            prompt: true,
            completion: true,
            total: false,
            cached: frame.usage.as_ref().is_some_and(|u| u.cached_tokens != 0)
                || (frame.dim_found && frame.dim_cached != 0),
        }
    } else {
        openproxy_types::UsagePresence::none()
    }
}

fn devin_frame_usage(frame: &wire::DevinFrame) -> Option<OpenAIUsage> {
    if let Some(u) = &frame.usage {
        return Some(devin_usage_to_openai(u));
    }
    if frame.dim_found {
        let cached = frame.dim_cached.clamp(0, i64::from(u32::MAX)) as u32;
        let prompt = (frame.dim_prompt.saturating_add(frame.dim_cached))
            .clamp(0, i64::from(u32::MAX)) as u32;
        let completion = frame.dim_completion.clamp(0, i64::from(u32::MAX)) as u32;
        return Some(OpenAIUsage {
            prompt_tokens: prompt,
            completion_tokens: completion,
            total_tokens: prompt.saturating_add(completion),
            prompt_tokens_details: (cached > 0).then_some(openproxy_types::PromptTokensDetails {
                cached_tokens: Some(cached),
            }),
        });
    }
    None
}

/// Translates one Devin data frame (flag bits cleared) into the chunk to
/// forward. Returns `None` when the frame carries no client-visible output
/// (timestamp/metadata-only frames keep liveness semantics upstream).
pub(crate) fn devin_frame_to_chunk(
    state: &mut DevinStreamState,
    frame: &wire::DevinFrame,
    chunk_id: &str,
    created: u64,
    model_name: &str,
) -> Option<UpstreamSseChunk> {
    if frame.stop_reason != 0 {
        state.last_stop_reason = frame.stop_reason;
    }

    let usage = devin_frame_usage(frame);
    let usage_presence = devin_frame_usage_presence(frame);
    let mut delta = serde_json::Map::new();
    let mut has_content = false;

    if !frame.text.is_empty() {
        delta.insert("content".into(), Value::String(frame.text.clone()));
        has_content = true;
    }
    if !frame.thinking_text.is_empty() {
        delta.insert(
            "reasoning_content".into(),
            Value::String(frame.thinking_text.clone()),
        );
        has_content = true;
    }

    let mut delta_tool_calls: Vec<Value> = Vec::new();
    if !frame.tool_call_deltas.is_empty() {
        let mut calls = Vec::with_capacity(frame.tool_call_deltas.len());
        for tc in &frame.tool_call_deltas {
            // Non-portable upstream ids are namespaced before the client sees
            // them (upstream `cpa_tid_v1_` encoding); request-side matching
            // decodes them back in `restore_devin_tool_call_ids`.
            let client_id = wire::encode_devin_tool_call_id(&tc.id);
            let Some((index, first_seen)) = devin_tool_index(state, &client_id) else {
                continue;
            };
            state.saw_tool_calls = true;
            has_content = true;
            let mut function = serde_json::Map::new();
            // Name is forwarded on any non-empty delta, not only the first:
            // continuation deltas may carry it late.
            if !tc.name.is_empty() {
                function.insert("name".into(), Value::String(tc.name.clone()));
            }
            let args = devin_tool_call_args(tc);
            if !args.is_empty() {
                function.insert("arguments".into(), Value::String(args.to_string()));
                has_content = true;
            }
            let mut call = serde_json::Map::new();
            call.insert("index".into(), json!(index));
            if first_seen {
                call.insert("id".into(), Value::String(client_id));
                call.insert("type".into(), json!("function"));
            }
            call.insert("function".into(), Value::Object(function));
            calls.push(Value::Object(call.clone()));
            delta_tool_calls.push(Value::Object(call));
        }
        delta.insert("tool_calls".into(), Value::Array(calls));
    }

    if delta.is_empty() && usage.is_none() && frame.stop_reason == 0 {
        return None;
    }

    let payload = json!({
        "id": chunk_id,
        "object": "chat.completion.chunk",
        "created": created,
        "model": model_name,
        "choices": [{
            "index": 0,
            "delta": Value::Object(delta),
            "finish_reason": null
        }]
    });

    Some(UpstreamSseChunk {
        raw_payload: None,
        payload,
        done: false,
        usage,
        usage_presence,
        stop_reason: None,
        delta_reasoning: (!frame.thinking_text.is_empty()).then(|| frame.thinking_text.clone()),
        delta_tool_calls,
        has_content,
    })
}

/// Builds the terminal chunk emitted when the EOS trailer arrives cleanly.
/// `finish_reason` comes from accumulated stream state because the trailer
/// carries only status metadata.
pub(crate) fn devin_done_chunk(
    state: &DevinStreamState,
    chunk_id: &str,
    created: u64,
    model_name: &str,
) -> UpstreamSseChunk {
    let finish_reason = devin_finish_reason(state.last_stop_reason, state.saw_tool_calls);
    let payload = json!({
        "id": chunk_id,
        "object": "chat.completion.chunk",
        "created": created,
        "model": model_name,
        "choices": [{
            "index": 0,
            "delta": {},
            "finish_reason": finish_reason
        }]
    });
    UpstreamSseChunk {
        raw_payload: None,
        payload,
        done: true,
        usage: None,
        usage_presence: openproxy_types::UsagePresence::none(),
        stop_reason: Some(finish_reason.to_string()),
        delta_reasoning: None,
        delta_tool_calls: Vec::new(),
        has_content: false,
    }
}

/// Folded unary shape: text is concatenated, thinking lands on
/// `extra.reasoning_content`, tool calls are assembled per-id in index order.
pub(crate) fn fold_devin_body_to_openai_response(
    body: &[u8],
    model_name: &str,
) -> Result<OpenAIResponse, CoreError> {
    let mut deframer = wire::DevinDeframer::new();
    deframer.push(body);

    let mut state = DevinStreamState::default();
    let mut text = String::new();
    let mut thinking = String::new();
    let mut usage: Option<OpenAIUsage> = None;
    let mut created = 0_u64;
    let mut response_id = String::new();
    let mut response_model: Option<String> = None;
    let mut tool_calls: std::collections::BTreeMap<u32, (String, String, String)> =
        std::collections::BTreeMap::new();

    loop {
        let frame_event = deframer
            .next_frame()
            .map_err(|e| CoreError::UpstreamConnection(format!("devin frame: {e}")))?;
        let Some(frame_event) = frame_event else {
            break;
        };
        if frame_event.flag & CONNECT_END_STREAM_MASK != 0 {
            if let Some((status, msg)) = wire::parse_devin_trailer_error(&frame_event.payload) {
                let class = crate::error_classification::classify_upstream_error(status, &msg);
                return Err(CoreError::UpstreamError {
                    status,
                    provider: "devin".into(),
                    model: model_name.to_string(),
                    body: msg,
                    is_proxy_rotated: false,
                    class,
                    is_hard_skip: class.is_hard_skip(),
                });
            }
            continue;
        }
        let frame = wire::parse_devin_frame(&frame_event.payload)
            .map_err(|e| CoreError::UpstreamConnection(format!("devin frame parse: {e}")))?;
        text.push_str(&frame.text);
        thinking.push_str(&frame.thinking_text);
        if frame.timestamp_secs > 0 {
            created = frame.timestamp_secs;
        }
        if response_id.is_empty() {
            response_id = if !frame.message_id.is_empty() {
                frame.message_id.clone()
            } else {
                frame.output_id.clone()
            };
        }
        if let Some(u) = devin_frame_usage(&frame) {
            usage = Some(u);
        }
        if let Some(u) = &frame.usage
            && !u.model_name.is_empty()
        {
            response_model = Some(u.model_name.clone());
        }
        if frame.stop_reason != 0 {
            state.last_stop_reason = frame.stop_reason;
        }
        for tc in &frame.tool_call_deltas {
            let Some((index, first_seen)) = devin_tool_index(&mut state, &tc.id) else {
                continue;
            };
            state.saw_tool_calls = true;
            let entry = tool_calls.entry(index).or_default();
            if first_seen {
                // Same namespacing as the streaming path so follow-up
                // requests round-trip through `restore_devin_tool_call_ids`.
                entry.0 = wire::encode_devin_tool_call_id(&tc.id);
            }
            // Latest non-empty name wins — it may arrive on a continuation
            // delta after the id-only opening delta.
            if !tc.name.is_empty() {
                entry.1 = tc.name.clone();
            }
            entry.2.push_str(devin_tool_call_args(tc));
        }
    }

    if deframer.has_partial() {
        return Err(CoreError::UpstreamConnection(
            "devin stream truncated mid-frame".into(),
        ));
    }

    if response_id.is_empty() {
        response_id = format!("chatcmpl_{}", uuid::Uuid::new_v4());
    }
    if created == 0 {
        created = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
    }

    let mut extra = serde_json::Map::new();
    if !thinking.is_empty() {
        extra.insert("reasoning_content".into(), Value::String(thinking));
    }
    let calls: Vec<Value> = tool_calls
        .into_values()
        .map(|(id, name, arguments)| {
            json!({
                "id": id,
                "type": "function",
                "function": { "name": name, "arguments": arguments }
            })
        })
        .collect();

    Ok(OpenAIResponse {
        id: response_id,
        object: "chat.completion".to_string(),
        created,
        model: response_model.unwrap_or_else(|| model_name.to_string()),
        choices: vec![OpenAIChoice {
            index: 0,
            message: OpenAIMessage {
                role: "assistant".to_string(),
                content: Some(Value::String(text)),
                name: None,
                tool_call_id: None,
                tool_calls: (!calls.is_empty()).then_some(calls),
                extra,
            },
            finish_reason: Some(
                devin_finish_reason(state.last_stop_reason, state.saw_tool_calls).to_string(),
            ),
        }],
        usage,
    })
}

#[cfg(test)]
#[path = "devin_tests.rs"]
mod tests;
