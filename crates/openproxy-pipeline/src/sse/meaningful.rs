//! Fail-closed detection of meaningful streaming tokens in SSE chunks.
//!
//! Shared between `openproxy-pipeline` (per-attempt pre-token buffering so empty
//! header deltas do not commit `StreamSink` or block failover) and
//! `openproxy-server` (delayed HTTP 200 SSE headers until the first real token).

use openproxy_types::TargetFormat;

/// Returns `true` when `chunk` contains only whitespace and/or SSE comment lines
/// (lines starting with `:`, such as `: keep-alive`).
pub fn sse_chunk_is_comment_only(chunk: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(chunk) else {
        return false;
    };
    let mut saw_non_empty = false;
    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        saw_non_empty = true;
        if !trimmed.starts_with(':') {
            return false;
        }
    }
    saw_non_empty || text.trim().is_empty()
}

/// Returns `true` when `chunk` contains at least one meaningful output token
/// that will actually be emitted to a client expecting `target_format`.
///
/// Fail-closed: pure keep-alive comments, `[DONE]`, empty role-only deltas,
/// `finish_reason: "error"`, usage-only metadata frames, Anthropic/Responses
/// lifecycle frames (`message_start`, `ping`, `response.created`,
/// `response.in_progress`), embedded error payloads, and invalid JSON return `false`.
pub fn sse_chunk_has_meaningful_token_for_format(
    chunk: &[u8],
    target_format: TargetFormat,
) -> bool {
    let Ok(text) = std::str::from_utf8(chunk) else {
        return false;
    };

    // Group consecutive `data:` lines per SSE event block (delimited by blank lines)
    // so multi-line SSE JSON payloads are parsed as a single JSON value.
    let mut data_buf = String::new();
    for raw_line in text.lines() {
        let trimmed_end = raw_line.trim_end_matches('\r');
        if trimmed_end.is_empty() {
            if !data_buf.is_empty() {
                if payload_has_meaningful_token(&data_buf, target_format) {
                    return true;
                }
                data_buf.clear();
            }
            continue;
        }
        if let Some(rest) = trimmed_end.strip_prefix("data:") {
            let line_data = rest.strip_prefix(' ').unwrap_or(rest);
            if !data_buf.is_empty() {
                data_buf.push('\n');
            }
            data_buf.push_str(line_data);
        }
    }
    if !data_buf.is_empty() && payload_has_meaningful_token(&data_buf, target_format) {
        return true;
    }
    false
}

fn non_empty_str(v: Option<&serde_json::Value>) -> bool {
    v.and_then(serde_json::Value::as_str)
        .is_some_and(|s| !s.is_empty())
}

fn payload_has_meaningful_token(raw_payload: &str, target_format: TargetFormat) -> bool {
    let payload = raw_payload.trim();
    if payload.is_empty() || payload == "[DONE]" {
        return false;
    }
    let Ok(val) = serde_json::from_str::<serde_json::Value>(payload) else {
        // Fail-closed on invalid/partial JSON or non-JSON proxy error text.
        return false;
    };

    // Never commit on embedded error payloads.
    if val.get("error").is_some_and(|v| !v.is_null()) {
        return false;
    }
    if let Some(ev_type) = val.get("type").and_then(serde_json::Value::as_str)
        && matches!(ev_type, "error" | "response.failed")
    {
        return false;
    }

    // OpenAI Chat Completions chunk format.
    if let Some(choices) = val.get("choices").and_then(serde_json::Value::as_array) {
        return choices_have_meaningful_token(choices, target_format);
    }

    // Native Anthropic / OpenAI Responses SSE event formats (fail-closed on lifecycle/metadata).
    let Some(ev_type) = val.get("type").and_then(serde_json::Value::as_str) else {
        return false;
    };

    match ev_type {
        // Anthropic Messages SSE
        "content_block_delta" => {
            let Some(delta) = val.get("delta") else {
                return false;
            };
            non_empty_str(delta.get("text"))
                || non_empty_str(delta.get("thinking"))
                || non_empty_str(delta.get("partial_json"))
        }
        "content_block_start" => val.get("content_block").is_some_and(|cb| {
            cb.get("type").and_then(serde_json::Value::as_str) == Some("tool_use")
                && non_empty_str(cb.get("name"))
        }),
        // OpenAI Responses SSE
        "response.output_text.delta"
        | "response.refusal.delta"
        | "response.reasoning_text.delta"
        | "response.reasoning_summary_text.delta"
        | "response.function_call_arguments.delta" => non_empty_str(val.get("delta")),
        "response.output_item.added" => val.get("item").is_some_and(|item| {
            item.get("type").and_then(serde_json::Value::as_str) == Some("function_call")
                && non_empty_str(item.get("name"))
        }),
        _ => false,
    }
}

fn choices_have_meaningful_token(
    choices: &[serde_json::Value],
    target_format: TargetFormat,
) -> bool {
    for choice in choices {
        if choice
            .get("finish_reason")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|s| !s.is_empty() && s != "error")
        {
            return true;
        }
        let Some(delta) = choice.get("delta") else {
            continue;
        };
        if non_empty_str(delta.get("content")) {
            return true;
        }
        if let Some(tool_calls) = delta
            .get("tool_calls")
            .and_then(serde_json::Value::as_array)
            && tool_calls.iter().any(tool_call_delta_has_payload)
        {
            return true;
        }
        match target_format {
            // `OpenAIToAnthropicSseStream` only emits `content`, `tool_calls`, and `finish_reason`.
            TargetFormat::Anthropic => {}
            // `OpenAIToResponsesSseStream` additionally emits `reasoning_content`.
            TargetFormat::Responses => {
                if non_empty_str(delta.get("reasoning_content")) {
                    return true;
                }
            }
            // OpenAI Chat Completions passthrough emits all delta fields.
            _ => {
                if non_empty_str(delta.get("refusal"))
                    || non_empty_str(delta.get("reasoning_content"))
                    || non_empty_str(delta.get("reasoning"))
                {
                    return true;
                }
                if let Some(fc) = delta.get("function_call")
                    && (non_empty_str(fc.get("name")) || non_empty_str(fc.get("arguments")))
                {
                    return true;
                }
                if let Some(audio) = delta.get("audio")
                    && (non_empty_str(audio.get("data"))
                        || non_empty_str(audio.get("transcript"))
                        || non_empty_str(audio.get("id")))
                {
                    return true;
                }
            }
        }
    }
    false
}

fn tool_call_delta_has_payload(tc: &serde_json::Value) -> bool {
    if non_empty_str(tc.get("id")) {
        return true;
    }
    if let Some(func) = tc.get("function")
        && (non_empty_str(func.get("name")) || non_empty_str(func.get("arguments")))
    {
        return true;
    }
    false
}

#[cfg(test)]
#[path = "../../tests/unit/sse__meaningful_tests.rs"]
mod tests;
