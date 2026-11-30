//! Accumulates an upstream SSE text response into an `OpenAIResponse`.
//!
//! Used when an upstream provider (such as OpenCode on its free tier)
//! requires `stream: true` even when the downstream client requested a unary
//! (non-streaming) completion, or when an upstream answers an HTTP 200 stream.

use crate::sse_accumulator::ResponseAccumulator;
use crate::translation::OpenAIResponse;
use openproxy_types::ResultExt;
use openproxy_types::TargetFormat;
use openproxy_types::error::{CoreError, Result};

fn feed_chunk_to_acc(
    acc: &mut ResponseAccumulator,
    mut chunk: crate::sse::UpstreamSseChunk,
) -> bool {
    if chunk.is_liveness() {
        // A usage-only frame (Gemini reports `usageMetadata` on metadata-only
        // frames) is not forwarded, but its counters must still reach the fold.
        if let Some(u) = chunk.usage.take() {
            acc.set_usage_with_presence(u, chunk.usage_presence);
        }
        return false;
    }
    let done = chunk.done;
    let usage = chunk.usage.take();
    let usage_presence = chunk.usage_presence;
    let stop_reason = chunk.stop_reason.take();
    let delta_reasoning = chunk.delta_reasoning.take();
    let json_str = chunk.into_json_string();

    if let Some(u) = usage {
        acc.set_usage_with_presence(u, usage_presence);
    }
    if let Some(sr) = stop_reason {
        acc.set_stop_reason(&sr);
    }
    if let Some(dr) = delta_reasoning {
        acc.append_reasoning(&dr);
    }
    acc.append_openai_raw(&json_str);
    done
}

/// Parse an SSE stream buffer into a unary `OpenAIResponse`.
pub fn parse_sse_stream_to_openai_response(
    target_format: TargetFormat,
    body_str: &str,
    model_name: &str,
) -> Result<OpenAIResponse> {
    parse_sse_stream_to_openai_response_with_presence(target_format, body_str, model_name)
        .map(|(response, _)| response)
}

/// Parse an SSE stream buffer into a unary `OpenAIResponse` together with the
/// per-field presence observed by the parsers while folding the frames.
///
/// Presence travels with the chunk and is merged by the accumulator; it is
/// never re-derived from the serialized response, which would mark every
/// zero-filled field as an upstream observation.
pub fn parse_sse_stream_to_openai_response_with_presence(
    target_format: TargetFormat,
    body_str: &str,
    model_name: &str,
) -> Result<(OpenAIResponse, openproxy_types::UsagePresence)> {
    let mut acc = ResponseAccumulator::new();
    let chunk_id = "chatcmpl_unary";
    let created = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());

    match target_format {
        TargetFormat::Openai => {
            for line in body_str.lines() {
                let trimmed = line.trim_end_matches(['\r', '\n']);
                if trimmed.is_empty() {
                    continue;
                }
                if let Some(chunk) = crate::sse::parse_openai_sse_line(trimmed)?
                    && feed_chunk_to_acc(&mut acc, chunk)
                {
                    break;
                }
            }
        }
        TargetFormat::CommandCodeGo => {
            let mut state = crate::sse::CommandCodeSseState::default();
            let mut saw_any_chunk = false;
            for line in body_str.lines() {
                let trimmed = line.trim_end_matches(['\r', '\n']);
                if trimmed.is_empty() {
                    continue;
                }
                if let Some(chunk) = crate::sse::parse_commandcode_sse_line(
                    trimmed, chunk_id, created, model_name, &mut state,
                )? {
                    saw_any_chunk = true;
                    if feed_chunk_to_acc(&mut acc, chunk) {
                        break;
                    }
                }
            }
            if let Some(r) = state.last_finish_step_reason.take() {
                acc.set_stop_reason(&r);
            }
            if let Some(u) = state.last_finish_step_usage.take() {
                acc.set_usage_with_presence(u, state.last_finish_step_usage_presence);
            }
            if !saw_any_chunk && acc.content_text().is_empty() {
                // If stream was completely empty of chunks, leave stop_reason None
            } else if !acc.has_stop_reason() && (!acc.content_text().is_empty() || saw_any_chunk) {
                acc.set_stop_reason("stop");
            }
        }
        TargetFormat::Anthropic => {
            let mut current_event_type: Option<String> = None;
            let mut tool_use_acc: std::collections::HashMap<
                u32,
                crate::sse::AnthropicToolUseAccumulator,
            > = std::collections::HashMap::new();
            let mut tool_call_index_counter = 0u32;

            for line in body_str.lines() {
                let trimmed = line.trim_end_matches(['\r', '\n']);
                if trimmed.is_empty() {
                    continue;
                }
                let Some(payload) =
                    crate::sse::parse_anthropic_sse_stream_line(trimmed, &mut current_event_type)?
                else {
                    continue;
                };

                if let Some(chunk) = crate::sse::translate_anthropic_sse_event(
                    &payload,
                    chunk_id,
                    created,
                    model_name,
                    &mut tool_use_acc,
                    &mut tool_call_index_counter,
                )? && feed_chunk_to_acc(&mut acc, chunk)
                {
                    break;
                }
            }
        }
        TargetFormat::Responses => {
            let mut state = crate::sse::ResponsesSseState::default();
            for line in body_str.lines() {
                let trimmed = line.trim_end_matches(['\r', '\n']);
                if trimmed.is_empty() {
                    continue;
                }
                if let Some(chunk) = crate::sse::parse_responses_sse_stream_line(
                    trimmed, chunk_id, created, model_name, &mut state,
                )? && feed_chunk_to_acc(&mut acc, chunk)
                {
                    break;
                }
            }
        }
        TargetFormat::Gemini => {
            let mut tool_call_index_counter = 0u32;
            let mut pending_sig: Option<String> = None;
            for line in body_str.lines() {
                let trimmed = line.trim_end_matches(['\r', '\n']);
                if trimmed.is_empty() {
                    continue;
                }
                if let Some(chunk) = crate::sse::parse_gemini_sse_line_with_sig(
                    trimmed,
                    chunk_id,
                    created,
                    model_name,
                    &mut tool_call_index_counter,
                    &mut pending_sig,
                )? && feed_chunk_to_acc(&mut acc, chunk)
                {
                    break;
                }
            }
        }
        TargetFormat::Atomesus => {
            for line in body_str.lines() {
                let trimmed = line.trim_end_matches(['\r', '\n']);
                if trimmed.is_empty() {
                    continue;
                }
                if let Some(chunk) =
                    crate::sse::parse_atomesus_sse_line(trimmed, chunk_id, created, model_name)?
                    && feed_chunk_to_acc(&mut acc, chunk)
                {
                    break;
                }
            }
        }
        TargetFormat::SystemOne => {
            return Err(CoreError::Parse(format!(
                "SSE streaming is not supported for target format {target_format}"
            )));
        }
        TargetFormat::Devin => {
            return Err(CoreError::Parse(
                "devin bodies are Connect-RPC frames; use fold_devin_body_to_openai_response"
                    .to_string(),
            ));
        }
    }

    let val = acc.finish(chunk_id, created, model_name);
    let response = serde_json::from_value(val)
        .ctx_parse("failed to parse accumulated sse into OpenAIResponse")?;
    Ok((response, acc.usage_presence()))
}

#[cfg(test)]
#[path = "../../tests/unit/sse__stream_to_value.rs"]
mod tests;
