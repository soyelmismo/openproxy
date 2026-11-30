//! Command Code SSE parser.
//!
//! Translates Command Code CLI SSE streams (`POST /alpha/generate`)
//! into OpenAI-format SSE chunks and supports unary SSE accumulation.

use super::{
    MAX_TOOL_CALLS, UpstreamSseChunk, make_text_delta, make_tool_call_delta, make_tool_call_start,
    parse_provider_json,
};
use openproxy_types::OpenAIUsage;
use openproxy_types::error::{CoreError, Result};
use serde_json::{Value, json};

#[derive(Default, Debug)]
pub struct CommandCodeSseState {
    pub tool_call_ids: Vec<String>,
    pub tool_calls_streamed: Vec<bool>,
    pub last_finish_step_reason: Option<String>,
    pub last_finish_step_usage: Option<OpenAIUsage>,
    pub last_finish_step_usage_presence: openproxy_types::UsagePresence,
}

fn extract_commandcode_tool_identity(val: &Value) -> (&str, &str) {
    let id = val
        .get("toolCallId")
        .or_else(|| val.get("id"))
        .and_then(Value::as_str)
        .unwrap_or("call_cc");
    let name = val
        .get("toolName")
        .or_else(|| val.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("");
    (id, name)
}

fn extract_commandcode_finish_and_usage(
    val: &Value,
) -> (
    Option<String>,
    Option<crate::translation::OpenAIUsage>,
    openproxy_types::UsagePresence,
) {
    let finish_reason = val
        .get("rawFinishReason")
        .or_else(|| val.get("finishReason"))
        .or_else(|| val.get("finish_reason"))
        .and_then(Value::as_str)
        .map(|r| openproxy_types::map_stop_reason_to_finish_reason(r).to_string());

    let usage_raw = val.get("totalUsage").or_else(|| val.get("usage"));
    let usage_presence = usage_raw.map_or_else(
        openproxy_types::UsagePresence::none,
        crate::dispatcher::translation::commandcode_usage_presence_in,
    );
    let usage = usage_raw.map(|u| {
        let prompt = u
            .get("promptTokens")
            .or_else(|| u.get("prompt_tokens"))
            .or_else(|| u.get("inputTokens"))
            .and_then(Value::as_u64);
        let completion = u
            .get("completionTokens")
            .or_else(|| u.get("completion_tokens"))
            .or_else(|| u.get("outputTokens"))
            .and_then(Value::as_u64);
        let total = u
            .get("totalTokens")
            .or_else(|| u.get("total_tokens"))
            .and_then(Value::as_u64)
            .or_else(|| match (prompt, completion) {
                (Some(p), Some(c)) => Some(p.saturating_add(c)),
                (Some(p), None) => Some(p),
                (None, Some(c)) => Some(c),
                _ => None,
            });
        let cached = u
            .get("cachedInputTokens")
            .or_else(|| {
                u.get("inputTokenDetails")
                    .and_then(|d| d.get("cacheReadTokens"))
            })
            .and_then(Value::as_u64)
            .and_then(|c| u32::try_from(c).ok());
        let prompt_details = cached.map(|c| openproxy_types::message::PromptTokensDetails {
            cached_tokens: Some(c),
        });
        super::build_openai_usage(prompt, completion, total, prompt_details)
    });

    (finish_reason, usage, usage_presence)
}

/// Parse a single Command Code SSE or NDJSON line into an OpenAI-format chunk.
pub fn parse_commandcode_sse_line(
    line: &str,
    chunk_id: &str,
    created: u64,
    model_name: &str,
    state: &mut CommandCodeSseState,
) -> Result<Option<UpstreamSseChunk>> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with(':') {
        return Ok(None);
    }

    let data_str = if let Some(rest) = trimmed.strip_prefix("data:") {
        let p = rest.trim_start();
        if p == "[DONE]" {
            return Ok(Some(UpstreamSseChunk::done()));
        }
        p
    } else if trimmed == "[DONE]" {
        return Ok(Some(UpstreamSseChunk::done()));
    } else if trimmed.starts_with('{') {
        trimmed
    } else {
        return Ok(None);
    };

    let val: Value = parse_provider_json(data_str, "commandcodego")?;

    let event_type = val.get("type").and_then(Value::as_str).unwrap_or("");

    if event_type == "error" || val.get("error").is_some() {
        let err_obj = val.get("error");
        let msg = err_obj
            .and_then(|e| {
                e.get("message")
                    .and_then(Value::as_str)
                    .or_else(|| e.as_str())
            })
            .or_else(|| val.get("message").and_then(Value::as_str))
            .unwrap_or("commandcode error");
        return Err(CoreError::upstream_error(
            500,
            "commandcodego",
            model_name,
            msg.to_string(),
            false,
        ));
    }

    match event_type {
        "text-delta" | "text" => {
            let text = val
                .get("text")
                .or_else(|| val.get("textDelta"))
                .or_else(|| val.get("delta"))
                .or_else(|| val.get("content"))
                .and_then(Value::as_str)
                .unwrap_or("");
            Ok(Some(make_text_delta(
                chunk_id, created, model_name, text, false,
            )))
        }
        "reasoning-delta" | "reasoning" => {
            let reasoning = val
                .get("text")
                .or_else(|| val.get("reasoningDelta"))
                .or_else(|| val.get("delta"))
                .or_else(|| val.get("textDelta"))
                .and_then(Value::as_str)
                .unwrap_or("");
            Ok(Some(make_text_delta(
                chunk_id, created, model_name, reasoning, true,
            )))
        }
        "tool-input-start" | "tool-call-start" => {
            let (id, name) = extract_commandcode_tool_identity(&val);

            if let Some(pos) = state.tool_call_ids.iter().position(|i| i == id) {
                return Ok(Some(make_tool_call_start(
                    chunk_id, created, model_name, pos as u32, id, name,
                )));
            }

            if state.tool_call_ids.len() >= MAX_TOOL_CALLS {
                tracing::warn!("CommandCodeSseState: tool_calls limit reached");
                return Ok(None);
            }

            state.tool_call_ids.push(id.to_string());
            state.tool_calls_streamed.push(false);
            let index = (state.tool_call_ids.len() - 1) as u32;

            Ok(Some(make_tool_call_start(
                chunk_id, created, model_name, index, id, name,
            )))
        }
        "tool-input-delta" => {
            let id = val
                .get("id")
                .or_else(|| val.get("toolCallId"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let delta = val
                .get("delta")
                .or_else(|| val.get("argsTextDelta"))
                .or_else(|| val.get("textDelta"))
                .and_then(Value::as_str)
                .unwrap_or("");

            let index = state
                .tool_call_ids
                .iter()
                .position(|i| i == id)
                .unwrap_or_else(|| {
                    if state.tool_call_ids.len() < MAX_TOOL_CALLS {
                        state.tool_call_ids.push(id.to_string());
                        state.tool_calls_streamed.push(true);
                        state.tool_call_ids.len() - 1
                    } else {
                        0
                    }
                });

            if index < state.tool_calls_streamed.len() {
                state.tool_calls_streamed[index] = true;
            }

            Ok(Some(make_tool_call_delta(
                chunk_id,
                created,
                model_name,
                index as u32,
                delta,
            )))
        }
        "tool-call" => {
            let (id, name) = extract_commandcode_tool_identity(&val);
            let args = val
                .get("input")
                .or_else(|| val.get("args"))
                .map(|a| {
                    if a.is_string() {
                        a.as_str().unwrap_or("").to_string()
                    } else {
                        serde_json::to_string(a).unwrap_or_default()
                    }
                })
                .unwrap_or_default();

            if let Some(index) = state.tool_call_ids.iter().position(|i| i == id) {
                if state
                    .tool_calls_streamed
                    .get(index)
                    .copied()
                    .unwrap_or(false)
                {
                    // Arguments already streamed via tool-input-delta.
                    // Re-emitting them would duplicate them in the client's
                    // SSE accumulator.
                    return Ok(None);
                }
                if index < state.tool_calls_streamed.len() {
                    state.tool_calls_streamed[index] = true;
                }
                return Ok(Some(make_tool_call_delta(
                    chunk_id,
                    created,
                    model_name,
                    index as u32,
                    &args,
                )));
            }

            if state.tool_call_ids.len() >= MAX_TOOL_CALLS {
                tracing::warn!("CommandCodeSseState: tool_calls limit reached");
                return Ok(None);
            }

            state.tool_call_ids.push(id.to_string());
            state.tool_calls_streamed.push(true);
            let index = (state.tool_call_ids.len() - 1) as u32;

            let tool_call = json!({
                "index": index,
                "id": id,
                "type": "function",
                "function": { "name": name, "arguments": args }
            });

            let payload = json!({
                "id": chunk_id,
                "object": "chat.completion.chunk",
                "created": created,
                "model": model_name,
                "choices": [{
                    "index": 0,
                    "delta": { "tool_calls": [&tool_call] },
                    "finish_reason": null,
                }]
            });

            Ok(Some(UpstreamSseChunk {
                raw_payload: None,
                payload,
                done: false,
                usage: None,
                usage_presence: openproxy_types::UsagePresence::none(),
                stop_reason: None,
                delta_reasoning: None,
                delta_tool_calls: vec![tool_call],
                has_content: true,
            }))
        }
        "finish" => {
            let (mut finish_reason, usage, usage_presence) =
                extract_commandcode_finish_and_usage(&val);
            let (usage, usage_presence) = match usage {
                Some(u) => (Some(u), usage_presence),
                None => (
                    state.last_finish_step_usage.take(),
                    state.last_finish_step_usage_presence,
                ),
            };

            if let Some(step_reason) = state.last_finish_step_reason.take()
                && (finish_reason.is_none()
                    || (finish_reason.as_deref() == Some("stop") && step_reason != "stop"))
            {
                finish_reason = Some(step_reason);
            }
            let finish_reason = finish_reason.unwrap_or_else(|| "stop".to_string());

            let payload = json!({
                "id": chunk_id,
                "object": "chat.completion.chunk",
                "created": created,
                "model": model_name,
                "choices": [{
                    "index": 0,
                    "delta": {},
                    "finish_reason": &finish_reason,
                }],
                "usage": usage.as_ref().map(|u| json!({
                    "prompt_tokens": u.prompt_tokens,
                    "completion_tokens": u.completion_tokens,
                    "total_tokens": u.total_tokens,
                })),
            });

            Ok(Some(UpstreamSseChunk {
                raw_payload: None,
                payload,
                done: true,
                usage,
                usage_presence,
                stop_reason: Some(finish_reason),
                delta_reasoning: None,
                delta_tool_calls: Vec::new(),
                has_content: false,
            }))
        }
        "finish-step" | "step-finish" => {
            let (finish_reason, usage, usage_presence) = extract_commandcode_finish_and_usage(&val);

            if let Some(r) = finish_reason {
                state.last_finish_step_reason = Some(r);
            }
            if let Some(u) = usage {
                state.last_finish_step_usage = Some(u);
                state.last_finish_step_usage_presence = usage_presence;
            }

            Ok(None)
        }
        "ping" | "heartbeat" | "start" | "start-step" | "step-start" | "text-start"
        | "text-end" | "reasoning-start" | "reasoning-end" | "provider-metadata"
        | "tool-result" => Ok(None),
        _ => Ok(None),
    }
}

#[cfg(test)]
#[path = "../../tests/unit/sse__commandcode.rs"]
mod tests;
