//! Stateful event translation with tool use accumulator.

use super::super::UpstreamSseChunk;
use super::accumulator::{AnthropicToolUseAccumulator, MAX_TOOL_ARGUMENTS_BYTES};
use super::payload::translate_anthropic_sse_payload;
use openproxy_types::ResultExt;
use openproxy_types::error::Result;

#[derive(serde::Deserialize, Default)]
struct AnthropicContentBlockDeltaProbe {
    #[serde(default)]
    index: Option<u32>,
    #[serde(default)]
    delta: Option<AnthropicDeltaProbe>,
}

#[derive(serde::Deserialize, Default)]
struct AnthropicDeltaProbe {
    #[serde(default, rename = "type")]
    delta_type: Option<String>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    thinking: Option<String>,
    #[serde(default, rename = "partial_json")]
    partial_json: Option<String>,
    /// Progress estimate the vendor attaches to a `thinking_delta` whose
    /// `thinking` string is empty — i.e. reasoning generated server-side
    /// and withheld from the stream. Not billed usage; see
    /// [`super::super::HIDDEN_THINKING_EVENTS`].
    #[serde(default, rename = "estimated_tokens")]
    estimated_tokens: Option<i64>,
}

#[derive(serde::Deserialize, Default)]
struct AnthropicContentBlockStartProbe {
    #[serde(default)]
    index: Option<u32>,
    #[serde(default)]
    content_block: Option<AnthropicContentBlockProbe>,
}

#[derive(serde::Deserialize, Default)]
struct AnthropicContentBlockStopProbe {
    #[serde(default)]
    index: Option<u32>,
}

#[derive(serde::Deserialize, Default)]
struct AnthropicContentBlockProbe {
    #[serde(default, rename = "type")]
    block_type: Option<String>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    /// Some vendors (MiniMax) ship the whole `tool_use` arguments object
    /// inline in `content_block_start` instead of streaming
    /// `input_json_delta` fragments. Capture it so the accumulated arguments
    /// are not left empty.
    #[serde(default)]
    input: Option<serde_json::Value>,
}

fn handle_anthropic_input_json_delta(
    delta: &AnthropicDeltaProbe,
    chunk_id: &str,
    created: u64,
    model: &str,
    acc: &mut AnthropicToolUseAccumulator,
) -> UpstreamSseChunk {
    let prev_len = acc.arguments.len();
    if let Some(partial) = delta.partial_json.as_deref()
        && prev_len + partial.len() <= MAX_TOOL_ARGUMENTS_BYTES
    {
        acc.arguments.push_str(partial);
    }
    let new_fragment = &acc.arguments[prev_len..];
    let chunk = serde_json::json!({
        "id": chunk_id,
        "object": "chat.completion.chunk",
        "created": created,
        "model": model,
        "choices": [{
            "index": 0,
            "delta": {
                "tool_calls": [{
                    "index": acc.index,
                    "function": {
                        "arguments": new_fragment
                    }
                }]
            },
            "finish_reason": null
        }]
    });
    let tool_call_obj = serde_json::json!({
        "index": acc.index,
        "function": {
            "arguments": new_fragment,
        }
    });
    UpstreamSseChunk {
        raw_payload: None,
        payload: chunk,
        done: false,
        usage: None,
        usage_presence: openproxy_types::UsagePresence::none(),
        stop_reason: None,
        delta_reasoning: None,
        delta_tool_calls: vec![tool_call_obj],
        has_content: true,
    }
}

fn handle_anthropic_thinking_delta(
    delta: &AnthropicDeltaProbe,
    chunk_id: &str,
    created: u64,
    model: &str,
) -> Option<UpstreamSseChunk> {
    let thinking = delta.thinking.as_deref().unwrap_or("");
    if thinking.is_empty() {
        // An empty `thinking` with a positive `estimated_tokens` estimate is
        // the vendor reporting reasoning it withholds from the stream. The
        // event used to be dropped here, so the pipeline never learned the
        // upstream was generating and the TTFT gate kept counting to its
        // deadline. Return liveness instead: the pipeline forwards nothing
        // but keeps the body stream alive. Zero, negative and non-integer
        // estimates are not progress claims and stay dropped.
        if delta.estimated_tokens.is_some_and(|n| n > 0) {
            return Some(UpstreamSseChunk::liveness());
        }
        return None;
    }
    Some(crate::sse::make_text_delta(
        chunk_id, created, model, thinking, true,
    ))
}

fn handle_anthropic_text_delta(
    delta: &AnthropicDeltaProbe,
    chunk_id: &str,
    created: u64,
    model: &str,
) -> Option<UpstreamSseChunk> {
    let text = delta.text.as_deref().unwrap_or("");
    if text.is_empty() {
        return None;
    }
    Some(crate::sse::make_text_delta(
        chunk_id, created, model, text, false,
    ))
}

fn translate_anthropic_content_block_delta(
    data_json: &str,
    chunk_id: &str,
    created: u64,
    model: &str,
    tool_use_acc: &mut std::collections::HashMap<u32, AnthropicToolUseAccumulator>,
) -> Result<Option<UpstreamSseChunk>> {
    let probe: AnthropicContentBlockDeltaProbe =
        super::super::parse_provider_json(data_json, "anthropic")?;
    let block_index = probe.index.unwrap_or(0);
    let delta = probe.delta.unwrap_or_default();
    let delta_type = delta.delta_type.as_deref().unwrap_or("");

    let chunk = match delta_type {
        "input_json_delta" => {
            let acc_opt = if tool_use_acc.contains_key(&block_index) {
                tool_use_acc.get_mut(&block_index)
            } else {
                tool_use_acc.values_mut().next()
            };
            acc_opt
                .map(|acc| handle_anthropic_input_json_delta(&delta, chunk_id, created, model, acc))
        }
        "thinking_delta" => handle_anthropic_thinking_delta(&delta, chunk_id, created, model),
        "signature_delta" => None,
        _ => handle_anthropic_text_delta(&delta, chunk_id, created, model),
    };

    Ok(chunk)
}

fn translate_anthropic_content_block_start(
    data_json: &str,
    chunk_id: &str,
    created: u64,
    model: &str,
    tool_use_acc: &mut std::collections::HashMap<u32, AnthropicToolUseAccumulator>,
    tool_call_index_counter: &mut u32,
) -> Result<Option<UpstreamSseChunk>> {
    let probe: AnthropicContentBlockStartProbe =
        super::super::parse_provider_json(data_json, "anthropic")?;
    let block_index = probe.index.unwrap_or(0);
    let block = probe.content_block.unwrap_or_default();
    let block_type = block.block_type.as_deref().unwrap_or("");

    if block_type != "tool_use" {
        return Ok(None);
    }

    let id = block.id.unwrap_or_default();
    let name = block.name.unwrap_or_default();
    let index = *tool_call_index_counter;
    *tool_call_index_counter += 1;

    let mut acc = AnthropicToolUseAccumulator::new_with_bounds(index, id.clone(), name.clone())?;
    // Seed inline `input` arguments when the vendor ships them upfront
    // (spec sends `{}` here; MiniMax may send the full object). Any later
    // `input_json_delta` fragments simply append — vendors that seed inline
    // do not also stream deltas for the same block.
    let mut inline_args = String::new();
    if let Some(input) = block.input.as_ref()
        && let Ok(serialized) = serde_json::to_string(input)
        && !serialized.is_empty()
        && serialized != "{}"
        && serialized.len() <= MAX_TOOL_ARGUMENTS_BYTES
    {
        acc.arguments.push_str(&serialized);
        inline_args = serialized;
    }
    if tool_use_acc.len() < crate::sse::MAX_TOOL_CALLS || tool_use_acc.contains_key(&block_index) {
        tool_use_acc.insert(block_index, acc);
    }

    let has_inline_args = !inline_args.is_empty();
    let chunk = serde_json::json!({
        "id": chunk_id,
        "object": "chat.completion.chunk",
        "created": created,
        "model": model,
        "choices": [{
            "index": 0,
            "delta": {
                "tool_calls": [{
                    "index": index,
                    "id": id,
                    "type": "function",
                    "function": {
                        "name": name,
                        "arguments": inline_args
                    }
                }]
            },
            "finish_reason": null
        }]
    });

    let tool_call_obj = serde_json::json!({
        "index": index,
        "id": id,
        "type": "function",
        "function": {
            "name": name,
            "arguments": inline_args
        }
    });

    Ok(Some(UpstreamSseChunk {
        raw_payload: None,
        payload: chunk,
        done: false,
        usage: None,
        usage_presence: openproxy_types::UsagePresence::none(),
        stop_reason: None,
        delta_reasoning: None,
        delta_tool_calls: vec![tool_call_obj],
        has_content: has_inline_args,
    }))
}

pub fn translate_anthropic_sse_event(
    payload: &str,
    chunk_id: &str,
    created: u64,
    model: &str,
    tool_use_acc: &mut std::collections::HashMap<u32, AnthropicToolUseAccumulator>,
    tool_call_index_counter: &mut u32,
) -> Result<Option<UpstreamSseChunk>> {
    let Some((event_type, data_json)) = payload.split_once('\n') else {
        return Ok(None);
    };

    match event_type {
        "ping" => Ok(None),
        "content_block_delta" => translate_anthropic_content_block_delta(
            data_json,
            chunk_id,
            created,
            model,
            tool_use_acc,
        ),
        "content_block_start" => translate_anthropic_content_block_start(
            data_json,
            chunk_id,
            created,
            model,
            tool_use_acc,
            tool_call_index_counter,
        ),
        "content_block_stop" => {
            if let Ok(stop_probe) = super::super::parse_provider_json::<
                AnthropicContentBlockStopProbe,
                _,
            >(data_json, "anthropic")
            {
                if let Some(idx) = stop_probe.index {
                    tool_use_acc.remove(&idx);
                } else {
                    tool_use_acc.clear();
                }
            }
            Ok(None)
        }
        "message" => translate_anthropic_full_message(data_json, chunk_id, created, model),
        "error" => translate_anthropic_inline_error(data_json),
        _ => {
            let rebuilt = format!("{event_type}\n{data_json}");
            translate_anthropic_sse_payload(&rebuilt, chunk_id, created, model)
        }
    }
}

/// Some vendors deliver the whole Anthropic message as a single SSE `data:`
/// event (`{"type":"message","content":[...]}`) instead of the incremental
/// `message_start`/`content_block_*`/`message_delta` sequence. Translate it
/// through the unary converter and emit one terminal OpenAI chunk carrying
/// the delta (content, reasoning, tool_calls) plus finish_reason.
fn translate_anthropic_full_message(
    data_json: &str,
    chunk_id: &str,
    created: u64,
    model: &str,
) -> Result<Option<UpstreamSseChunk>> {
    let resp: crate::translation::AnthropicResponse =
        serde_json::from_str(data_json).ctx_parse("anthropic sse full message")?;
    let openai = crate::translation::anthropic_to_openai(&resp);

    let mut delta = serde_json::Map::new();
    delta.insert("role".to_string(), serde_json::json!("assistant"));
    let mut reasoning_out = String::new();
    let mut has_content = false;
    if let Some(choice) = openai.choices.first() {
        if let Some(c) = choice
            .message
            .content
            .as_ref()
            .and_then(serde_json::Value::as_str)
            && !c.is_empty()
        {
            delta.insert("content".to_string(), serde_json::json!(c));
            has_content = true;
        }
        for key in ["reasoning", "reasoning_content"] {
            if let Some(r) = choice
                .message
                .extra
                .get(key)
                .and_then(serde_json::Value::as_str)
                && !r.is_empty()
            {
                delta.insert(key.to_string(), serde_json::json!(r));
                reasoning_out = r.to_string();
                has_content = true;
            }
        }
        if let Some(tc) = choice.message.tool_calls.as_ref() {
            delta.insert("tool_calls".to_string(), serde_json::json!(tc));
            has_content = true;
        }
    }
    let finish_reason = openai
        .choices
        .first()
        .and_then(|c| c.finish_reason.clone())
        .unwrap_or_else(|| "stop".to_string());
    let usage_presence = serde_json::from_str::<serde_json::Value>(data_json).map_or_else(
        |_| openproxy_types::UsagePresence::none(),
        |raw| crate::dispatcher::translation::anthropic_usage_presence(&raw),
    );

    let payload = serde_json::json!({
        "id": chunk_id,
        "object": "chat.completion.chunk",
        "created": created,
        "model": model,
        "choices": [{
            "index": 0,
            "delta": serde_json::Value::Object(delta),
            "finish_reason": finish_reason
        }]
    });

    Ok(Some(UpstreamSseChunk {
        raw_payload: None,
        payload,
        done: true,
        usage: openai.usage,
        usage_presence,
        stop_reason: resp.stop_reason,
        delta_reasoning: (!reasoning_out.is_empty()).then_some(reasoning_out),
        delta_tool_calls: Vec::new(),
        has_content,
    }))
}

/// Anthropic-style inline error event (`{"type":"error","error":{...}}`)
/// surfaced as a terminal failure instead of a silent drop.
fn translate_anthropic_inline_error(data_json: &str) -> Result<Option<UpstreamSseChunk>> {
    let probe =
        serde_json::from_str::<serde_json::Value>(data_json).ctx_parse("anthropic sse error")?;
    let message = probe
        .get("error")
        .and_then(|e| e.get("message"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("upstream error event");
    let err_type = probe
        .get("error")
        .and_then(|e| e.get("type"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or("error");
    Err(openproxy_types::error::CoreError::UpstreamConnection(
        format!("{err_type}: {message}"),
    ))
}

#[cfg(test)]
#[path = "../../../tests/unit/sse__anthropic__events.rs"]
mod tests;
