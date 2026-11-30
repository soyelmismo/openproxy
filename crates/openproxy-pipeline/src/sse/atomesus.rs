//! Atomesus SSE parser.

use super::{UpstreamSseChunk, make_text_delta, parse_provider_json, parse_sse_data_or_done};
use openproxy_types::error::Result;
use serde_json::Value;

/// Parse an Atomesus SSE line and translate it into an OpenAI-format chunk.
pub fn parse_atomesus_sse_line(
    line: &str,
    chunk_id: &str,
    created: u64,
    model_name: &str,
) -> Result<Option<UpstreamSseChunk>> {
    let data_str = match parse_sse_data_or_done(line) {
        super::SseDataOrDone::Payload(p) => p,
        super::SseDataOrDone::Done => return Ok(Some(UpstreamSseChunk::done())),
        super::SseDataOrDone::Skip => return Ok(None),
    };
    let val: Value = parse_provider_json(data_str, "atomesus")?;
    let event_type = val.get("type").and_then(|v| v.as_str()).unwrap_or("");
    match event_type {
        "heartbeat" | "start" => Ok(None),
        "content" => {
            let content_str = val.get("content").and_then(|v| v.as_str()).unwrap_or("");
            Ok(Some(make_text_delta(
                chunk_id,
                created,
                model_name,
                content_str,
                false,
            )))
        }
        "thinking" => {
            let thought_str = val.get("content").and_then(|v| v.as_str()).unwrap_or("");
            Ok(Some(make_text_delta(
                chunk_id,
                created,
                model_name,
                thought_str,
                true,
            )))
        }
        _ => Ok(None),
    }
}

#[cfg(test)]
#[path = "../../tests/unit/sse__atomesus.rs"]
mod tests;
