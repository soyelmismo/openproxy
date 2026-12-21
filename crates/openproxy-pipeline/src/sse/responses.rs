//! OpenAI Responses API SSE parser.

use super::{
    MAX_TOOL_CALLS, UpstreamSseChunk, make_text_delta, parse_provider_json, parse_sse_data_or_done,
};
use crate::translation::OpenAIUsage;
use openproxy_types::error::{CoreError, Result};
use serde_json::Value;

/// Maximum allowed bytes for accumulated tool call arguments in the Responses API path.
/// Prevents unbounded string growth per tool call from accumulated delta fragments.
pub(crate) const MAX_RESPONSES_TOOL_CALL_ARGS_BYTES: usize = 1_048_576; // 1 MiB

#[derive(Default, Debug)]
pub struct ResponsesSseState {
    pub tool_calls: Vec<serde_json::Value>,
    pub usage: Option<OpenAIUsage>,
    pub usage_presence: openproxy_types::UsagePresence,
    pub(crate) reasoning: ResponsesReasoning,
}

/// Per-response transport metadata. Never retain item IDs, text or ciphertext.
#[derive(Default, Debug)]
pub(crate) struct ResponsesReasoning {
    pub(crate) idle_ceiling_ms: Option<u64>,
    pub(crate) active: bool,
    pub(crate) starts: u32,
    pub(crate) ends: u32,
    pub(crate) signals: u32,
    pub(crate) first: Option<std::time::Instant>,
    pub(crate) last: Option<std::time::Instant>,
    // Summaries may arrive after the item or concurrently with the answer.
    // A late summary must not restart the protected window.
    output_started: bool,
}

impl ResponsesReasoning {
    fn signal(&mut self, explicit_start: bool) {
        if explicit_start {
            self.output_started = false;
        }
        if !self.active && !self.output_started {
            self.active = true;
            self.starts = self.starts.saturating_add(1);
        }
        self.note_signal();
    }

    fn note_signal(&mut self) {
        let now = std::time::Instant::now();
        self.first.get_or_insert(now);
        self.last = Some(now);
        self.signals = self.signals.saturating_add(1);
    }

    fn finish(&mut self) {
        if self.active {
            self.ends = self.ends.saturating_add(1);
            self.active = false;
        }
        self.output_started = true;
    }

    /// Keep the idle-chunk ceiling active while reasoning is in progress or
    /// before any non-reasoning output item/delta has started. Responses
    /// backends (notably Codex) emit `response.created` / `response.in_progress`
    /// right away and may then think silently server-side before emitting even
    /// the first `response.output_item.added(reasoning)` event.
    pub(crate) fn should_use_idle_ceiling(&self) -> bool {
        self.active || !self.output_started
    }
}

fn extract_function_call_ids(item: &serde_json::Value) -> (&str, &str) {
    let item_id = item.get("id").and_then(|v| v.as_str()).unwrap_or("");
    let call_id = item
        .get("call_id")
        .and_then(|v| v.as_str())
        .unwrap_or(if item_id.is_empty() {
            "call_xyz"
        } else {
            item_id
        });
    (item_id, call_id)
}

fn reconcile_tool_call_arguments(
    tool_calls: &mut [serde_json::Value],
    item_id: &str,
    call_id: &str,
    authoritative_args: &str,
    chunk_id: &str,
    created: u64,
    model_name: &str,
) -> Option<UpstreamSseChunk> {
    let index = find_tool_call_index(tool_calls, item_id, call_id)?;
    let tc = tool_calls.get_mut(index)?;
    let func = tc.get_mut("function").and_then(|v| v.as_object_mut())?;
    let args = func.get_mut("arguments")?;
    let current_args = args.as_str()?;

    let missing_delta = if authoritative_args.len() > current_args.len()
        && authoritative_args.starts_with(current_args)
    {
        authoritative_args.get(current_args.len()..).unwrap_or("")
    } else if current_args.is_empty() && !authoritative_args.is_empty() {
        authoritative_args
    } else {
        ""
    };

    *args = serde_json::Value::String(authoritative_args.to_string());

    if missing_delta.is_empty() {
        None
    } else {
        Some(super::make_tool_call_delta(
            chunk_id,
            created,
            model_name,
            index as u32,
            missing_delta,
        ))
    }
}

fn find_tool_call_index(tool_calls: &[Value], item_id: &str, call_id: &str) -> Option<usize> {
    for (i, tc) in tool_calls.iter().enumerate().rev() {
        if !item_id.is_empty() && tc.get("item_id").and_then(Value::as_str) == Some(item_id) {
            return Some(i);
        }
        if !call_id.is_empty() && tc.get("id").and_then(Value::as_str) == Some(call_id) {
            return Some(i);
        }
    }
    None
}

pub fn parse_responses_sse_stream_line(
    line: &str,
    chunk_id: &str,
    created: u64,
    model_name: &str,
    state: &mut ResponsesSseState,
) -> Result<Option<UpstreamSseChunk>> {
    let data = match parse_sse_data_or_done(line) {
        super::SseDataOrDone::Payload(p) => p,
        super::SseDataOrDone::Done => {
            state.reasoning.finish();
            let mut chunk = UpstreamSseChunk::done();
            chunk.usage = state.usage.clone();
            chunk.usage_presence = state.usage_presence;
            return Ok(Some(chunk));
        }
        super::SseDataOrDone::Skip => return Ok(None),
    };

    let value: Value = parse_provider_json(data, "responses")?;

    if let Some(error) = value
        .get("error")
        .or_else(|| value.get("response").and_then(|r| r.get("error")))
        .filter(|e| !e.is_null())
    {
        let msg = if let Some(m) = error.get("message").and_then(Value::as_str) {
            if let Some(code) = error.get("code").and_then(Value::as_str) {
                format!("{code}: {m}")
            } else {
                m.to_string()
            }
        } else {
            error.to_string()
        };
        return Err(CoreError::upstream_error(
            500,
            "responses",
            model_name,
            msg,
            false,
        ));
    }

    let event_type = value.get("type").and_then(|v| v.as_str()).unwrap_or("");
    let usage_raw = value
        .get("usage")
        .or_else(|| value.get("response").and_then(|r| r.get("usage")));
    let usage_presence = usage_raw.map_or_else(
        openproxy_types::UsagePresence::none,
        crate::dispatcher::translation::openai_usage_presence_in,
    );
    let usage = crate::translation::responses::extract_responses_usage(&value, false);

    if let Some(ref u) = usage {
        let (merged, merged_presence) = match state.usage.take() {
            Some(existing) => crate::sse::merge_usage_with_presence(
                existing,
                state.usage_presence,
                u.clone(),
                usage_presence,
            ),
            None => (u.clone(), state.usage_presence.merge(usage_presence)),
        };
        state.usage = Some(merged);
        state.usage_presence = merged_presence;
    }

    if matches!(event_type, "response.created" | "response.in_progress") {
        return Ok(Some(UpstreamSseChunk::liveness()));
    }

    match event_type {
        "response.reasoning_summary_part.added" => {
            state.reasoning.signal(false);
            return Ok(Some(UpstreamSseChunk::liveness()));
        }
        "response.reasoning_summary_part.done"
        | "response.reasoning_summary_text.done"
        | "response.reasoning_summary.done"
        | "response.reasoning_text.done" => {
            // A part is not an item: another summary part may follow.
            state.reasoning.note_signal();
            return Ok(Some(UpstreamSseChunk::liveness()));
        }
        "response.output_item.done"
            if value
                .get("item")
                .and_then(|i| i.get("type"))
                .and_then(Value::as_str)
                == Some("reasoning") =>
        {
            // Closing a reasoning item does not guarantee immediate visible output:
            // Responses/Codex models may pause server-side before emitting another
            // reasoning item, a tool call, or the first text delta. Keep the ceiling
            // active until a non-reasoning item, output delta, or terminal event.
            state.reasoning.note_signal();
            return Ok(Some(UpstreamSseChunk::liveness()));
        }
        "response.done"
        | "response.completed"
        | "response.incomplete"
        | "response.output_text.delta"
        | "response.text.delta"
        | "response.audio.delta"
        | "response.custom_tool_call_input.delta"
        | "response.function_call_arguments.delta"
        | "response.function_call_arguments.done" => state.reasoning.finish(),
        _ => {}
    }

    if event_type == "response.output_item.added"
        && let Some(item) = value.get("item")
    {
        let item_type = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
        if item_type == "reasoning" {
            state.reasoning.signal(true);
            return Ok(Some(UpstreamSseChunk::liveness()));
        }
        state.reasoning.finish();
        if item_type == "function_call" {
            let (item_id, call_id) = extract_function_call_ids(item);
            let name = item.get("name").and_then(|v| v.as_str()).unwrap_or("");

            let existing_idx = find_tool_call_index(&state.tool_calls, item_id, call_id);
            let tc_index = match existing_idx {
                Some(idx) => idx,
                None => {
                    if state.tool_calls.len() >= MAX_TOOL_CALLS {
                        tracing::warn!(
                            count = state.tool_calls.len(),
                            max = MAX_TOOL_CALLS,
                            "ResponsesSseState: tool_calls limit reached — dropping new call"
                        );
                        return Ok(None);
                    }
                    state.tool_calls.push(serde_json::json!({
                        "id": call_id,
                        "item_id": item_id,
                        "type": "function",
                        "function": { "name": name, "arguments": "" }
                    }));
                    state.tool_calls.len() - 1
                }
            };

            let chunk = super::make_tool_call_start(
                chunk_id,
                created,
                model_name,
                tc_index as u32,
                call_id,
                name,
            );
            return Ok(Some(chunk));
        }
        if item_type == "message" {
            return Ok(Some(UpstreamSseChunk::liveness()));
        }
    }

    if event_type == "response.function_call_arguments.delta"
        && let Some(delta) = value.get("delta").and_then(|v| v.as_str())
    {
        let item_id = value.get("item_id").and_then(|v| v.as_str()).unwrap_or("");
        let call_id = value
            .get("call_id")
            .or_else(|| value.get("id"))
            .and_then(|v| v.as_str())
            .unwrap_or("");

        if state.tool_calls.is_empty() {
            return Ok(None);
        }

        let index = find_tool_call_index(&state.tool_calls, item_id, call_id)
            .unwrap_or_else(|| state.tool_calls.len().saturating_sub(1));

        if let Some(tc) = state.tool_calls.get_mut(index)
            && let Some(func) = tc.get_mut("function").and_then(|v| v.as_object_mut())
            && let Some(args) = func.get_mut("arguments")
            && let Some(args_str) = args.as_str()
        {
            if args_str.len().saturating_add(delta.len()) > MAX_RESPONSES_TOOL_CALL_ARGS_BYTES {
                tracing::warn!(
                    current_len = args_str.len(),
                    delta_len = delta.len(),
                    max = MAX_RESPONSES_TOOL_CALL_ARGS_BYTES,
                    "ResponsesSseState: tool call arguments limit reached — dropping delta"
                );
            } else {
                let mut new_args = args_str.to_string();
                new_args.push_str(delta);
                *args = serde_json::Value::String(new_args);
            }
        }

        let chunk = super::make_tool_call_delta(chunk_id, created, model_name, index as u32, delta);
        return Ok(Some(chunk));
    }

    if event_type == "response.function_call_arguments.done" {
        let item_id = value.get("item_id").and_then(|v| v.as_str()).unwrap_or("");
        let call_id = value
            .get("call_id")
            .or_else(|| value.get("id"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        let authoritative_args = value
            .get("arguments")
            .and_then(|v| v.as_str())
            .unwrap_or("");

        return Ok(reconcile_tool_call_arguments(
            &mut state.tool_calls,
            item_id,
            call_id,
            authoritative_args,
            chunk_id,
            created,
            model_name,
        ));
    }

    if event_type == "response.output_item.done"
        && let Some(item) = value.get("item")
    {
        let item_type = item.get("type").and_then(|v| v.as_str()).unwrap_or("");
        if item_type == "function_call" {
            let (item_id, call_id) = extract_function_call_ids(item);
            let authoritative_args = item.get("arguments").and_then(|v| v.as_str()).unwrap_or("");

            return Ok(reconcile_tool_call_arguments(
                &mut state.tool_calls,
                item_id,
                call_id,
                authoritative_args,
                chunk_id,
                created,
                model_name,
            ));
        }
        return Ok(None);
    }

    if event_type == "response.content_part.added"
        && let Some(part) = value.get("part")
    {
        let text = part.get("text").and_then(|v| v.as_str()).unwrap_or("");
        if !text.is_empty() {
            state.reasoning.finish();
            return Ok(Some(make_text_delta(
                chunk_id, created, model_name, text, false,
            )));
        }
    }

    if matches!(
        event_type,
        "response.reasoning_text.delta"
            | "response.reasoning_summary.delta"
            | "response.reasoning_summary_text.delta"
    ) {
        state.reasoning.signal(false);
        let delta = value.get("delta").and_then(|v| v.as_str()).unwrap_or("");
        if !delta.is_empty() {
            return Ok(Some(make_text_delta(
                chunk_id, created, model_name, delta, true,
            )));
        }
        return Ok(Some(UpstreamSseChunk::liveness()));
    }

    if matches!(
        event_type,
        "response.output_text.delta" | "response.text.delta" | "response.audio.delta"
    ) {
        let delta = value.get("delta").and_then(|v| v.as_str()).unwrap_or("");
        if !delta.is_empty() {
            return Ok(Some(make_text_delta(
                chunk_id, created, model_name, delta, false,
            )));
        }
        return Ok(Some(UpstreamSseChunk::liveness()));
    }

    if matches!(
        event_type,
        "response.done" | "response.completed" | "response.incomplete"
    ) {
        let incomplete_reason = value
            .get("response")
            .and_then(|r| r.get("incomplete_details"))
            .and_then(|d| d.get("reason"))
            .and_then(|s| s.as_str());

        let stop_reason = match incomplete_reason {
            Some("max_output_tokens") => Some("length".to_string()),
            Some("content_filter") => Some("content_filter".to_string()),
            _ if !state.tool_calls.is_empty() => Some("tool_calls".to_string()),
            _ => Some("stop".to_string()),
        };

        let _ = (usage, usage_presence);
        let (final_usage, final_usage_presence) = (state.usage.clone(), state.usage_presence);
        // The snapshot stays raw: an absent upstream total remains absent from
        // presence and zero in the fold. The wire payload, however, keeps the
        // historical behavior of deriving prompt + completion when the total
        // was not observed, without promoting it to an observed value.
        let wire_usage = final_usage.as_ref().map(|u| {
            let mut wire = u.clone();
            if !final_usage_presence.total {
                wire.total_tokens = wire.prompt_tokens.saturating_add(wire.completion_tokens);
            }
            wire
        });
        return Ok(Some(UpstreamSseChunk {
            raw_payload: None,
            payload: serde_json::json!({
                "id": chunk_id,
                "object": "chat.completion.chunk",
                "created": created,
                "model": model_name,
                "choices": [{
                    "index": 0,
                    "delta": {},
                    "finish_reason": stop_reason
                }],
                "usage": wire_usage
            }),
            done: false,
            usage: final_usage,
            usage_presence: final_usage_presence,
            stop_reason,
            delta_reasoning: None,
            delta_tool_calls: Vec::new(),
            has_content: false,
        }));
    }

    Ok(None)
}

#[cfg(test)]
#[path = "../../tests/unit/sse__responses_tests.rs"]
mod tests;
