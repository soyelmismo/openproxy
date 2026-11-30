//! OpenAI-compatible SSE parser.

use super::{UpstreamSseChunk, parse_provider_json, parse_sse_data_or_done};
use openproxy_types::error::Result;
use openproxy_types::message::PromptTokensDetails;
use serde_json::Value;

/// Extracts chunk metadata only. serde skips the fields the proxy does not
/// need (`delta.content`, `tool_calls`) without allocating them, which is
/// cheaper than parsing into `Value` per chunk. `usage` stays as raw
/// `Value`: free-tier gateways mix OpenAI and Anthropic-style token names
/// (`prompt_tokens` next to `input_tokens`) in one usage object, which
/// serde's derive rejects as `duplicate field`.
#[derive(serde::Deserialize)]
struct OpenAiSseProbe {
    #[serde(default)]
    usage: Option<Value>,
    #[serde(default)]
    choices: Option<Vec<OpenAiChoiceProbe>>,
}

#[derive(serde::Deserialize)]
struct OpenAiChoiceProbe {
    finish_reason: Option<String>,
    #[serde(default)]
    delta: Option<OpenAiDeltaProbe>,
}

#[derive(serde::Deserialize)]
struct OpenAiDeltaProbe {
    #[serde(default)]
    reasoning_content: Option<String>,
}

#[inline]
fn has_non_null_key(bytes: &[u8], key: &[u8]) -> bool {
    let mut pos = 0;
    while let Some(idx) = memchr::memmem::find(&bytes[pos..], key) {
        let after_key = pos + idx + key.len();
        let mut i = after_key;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < bytes.len() && bytes[i] == b':' {
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            let is_null = bytes[i..].starts_with(b"null")
                && bytes.get(i + 4).is_some_and(|&b| {
                    matches!(b, b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n')
                });
            if !is_null {
                return true;
            }
        }
        pos = after_key;
    }
    false
}

#[inline]
fn sse_openai_probe_needed(payload: &str) -> bool {
    let bytes = payload.as_bytes();
    has_non_null_key(bytes, b"\"finish_reason\"")
        || has_non_null_key(bytes, b"\"usage\"")
        || has_non_null_key(bytes, b"\"reasoning_content\"")
}

/// Parse a single SSE line from an OpenAI-compatible upstream.
///
/// Returns `Ok(None)` for empty lines, comments, and `[DONE]` sentinels.
/// Returns `Ok(Some(chunk))` for valid data lines.
pub fn parse_openai_sse_line(line: &str) -> Result<Option<UpstreamSseChunk>> {
    let payload = match parse_sse_data_or_done(line) {
        super::SseDataOrDone::Payload(p) => p,
        super::SseDataOrDone::Done => return Ok(Some(UpstreamSseChunk::done())),
        super::SseDataOrDone::Skip => return Ok(None),
    };
    // Fast path: the probe only ever reads non-null `usage`, `finish_reason`
    // and `delta.reasoning_content`. Standard OpenAI chunks include
    // `"finish_reason":null` (and often `"usage":null`) on every token delta;
    // scanning for non-null values skips full JSON deserialization on >95% of
    // streaming chunks.
    if !sse_openai_probe_needed(payload) {
        return Ok(Some(UpstreamSseChunk {
            raw_payload: Some(payload.to_string()),
            payload: Value::Null,
            done: false,
            usage: None,
            usage_presence: openproxy_types::UsagePresence::none(),
            stop_reason: None,
            delta_reasoning: None,
            delta_tool_calls: Vec::new(),
            has_content: true,
        }));
    }
    // Only usage and finish_reason are read; delta content and tool
    // calls are skipped.
    let probe: OpenAiSseProbe = parse_provider_json(payload, "openai")?;

    let observed_usage = probe
        .usage
        .as_ref()
        .map(crate::dispatcher::translation::openai_observed_usage_in);
    let usage_presence = observed_usage.map_or_else(
        openproxy_types::UsagePresence::none,
        crate::dispatcher::translation::ObservedUsage::presence,
    );
    let usage = observed_usage.map(|obs| crate::translation::OpenAIUsage {
        prompt_tokens: obs.prompt.unwrap_or(0),
        completion_tokens: obs.completion.unwrap_or(0),
        total_tokens: obs.total.unwrap_or(0),
        prompt_tokens_details: obs.cached.map(|c| PromptTokensDetails {
            cached_tokens: Some(c),
        }),
    });
    // o1-style reasoning models (o1, o3, deepseek-r1) emit
    // `delta.reasoning_content` on chunks that also carry `usage` or a
    // non-null `finish_reason`, the slow path. Surface it on
    // `delta_reasoning` so the accumulator persists it as
    // `choices[0].message.reasoning_content`.
    let (delta_reasoning, finish_reason) = match probe.choices.and_then(|mut c| c.pop()) {
        Some(choice) => {
            let reasoning = choice.delta.and_then(|d| d.reasoning_content);
            (reasoning, choice.finish_reason)
        }
        None => (None, None),
    };

    Ok(Some(UpstreamSseChunk {
        raw_payload: Some(payload.to_string()),
        payload: Value::Null,
        done: false,
        usage,
        usage_presence,
        stop_reason: finish_reason,
        delta_reasoning,
        delta_tool_calls: Vec::new(),
        has_content: true,
    }))
}

#[cfg(test)]
#[path = "../../tests/unit/sse__openai.rs"]
mod tests;
