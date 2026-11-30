//! Gemini SSE parser.

use super::{UpstreamSseChunk, parse_provider_json, parse_sse_data_or_done};
use crate::translation::OpenAIUsage;
use openproxy_types::ResultExt;
use openproxy_types::error::Result;
use serde_json::{Value, json};

/// Reads only the fields the proxy needs. Skipping unknown fields (`role`,
/// `index`, `safetyRatings`) avoids the allocation a per-chunk
/// `from_str::<Value>` would cost. `#[serde(rename = ...)]` maps Gemini's
/// camelCase wire format onto Rust snake_case.
#[derive(serde::Deserialize, Default)]
struct GeminiSseProbe {
    #[serde(default)]
    candidates: Vec<GeminiCandidateProbe>,
    #[serde(default, rename = "usageMetadata")]
    usage_metadata: Option<GeminiUsageProbe>,
    // The snake_case spelling is a separate field instead of a
    // `#[serde(alias)]`: upstreams do emit both spellings in one object, and
    // an alias makes serde reject the frame with `duplicate field`. CamelCase
    // keeps canonical precedence in `extract_gemini_usage_metadata`.
    #[serde(default, rename = "usage_metadata")]
    usage_metadata_snake: Option<GeminiUsageProbe>,
    #[serde(default)]
    response: Option<GeminiInnerSseProbe>,
}

#[derive(serde::Deserialize, Default)]
struct GeminiInnerSseProbe {
    #[serde(default)]
    candidates: Vec<GeminiCandidateProbe>,
    #[serde(default, rename = "usageMetadata")]
    usage_metadata: Option<GeminiUsageProbe>,
    #[serde(default, rename = "usage_metadata")]
    usage_metadata_snake: Option<GeminiUsageProbe>,
}

#[derive(serde::Deserialize, Default)]
struct GeminiCandidateProbe {
    #[serde(default)]
    content: Option<GeminiContentProbe>,
    #[serde(default, rename = "finishReason")]
    finish_reason: Option<String>,
    #[serde(default, rename = "finishMessage")]
    finish_message: Option<String>,
}

#[derive(serde::Deserialize, Default)]
struct GeminiContentProbe {
    #[serde(default)]
    parts: Vec<GeminiPartProbe>,
}

#[derive(serde::Deserialize, Default, Clone)]
struct GeminiFunctionCallProbe {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    args: Option<serde_json::Value>,
    #[serde(default)]
    id: Option<String>,
}

#[derive(serde::Deserialize, Default)]
struct GeminiPartProbe {
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    thought: Option<bool>,
    #[serde(default, rename = "functionCall")]
    function_call: Option<GeminiFunctionCallProbe>,
    #[serde(default, rename = "thoughtSignature")]
    thought_signature: Option<String>,
    #[serde(default, rename = "thought_signature")]
    thought_signature_snake: Option<String>,
}

/// Gemini usage counters. CamelCase and snake_case are separate fields on
/// purpose: an upstream can emit both spellings in the same object, and
/// `#[serde(alias)]` would abort the frame with `duplicate field`. The
/// canonical camelCase spelling takes precedence; snake_case is the fallback.
#[derive(serde::Deserialize, Default)]
struct GeminiUsageProbe {
    #[serde(default, rename = "promptTokenCount")]
    prompt_tokens: Option<u64>,
    #[serde(default, rename = "prompt_token_count")]
    prompt_tokens_snake: Option<u64>,
    #[serde(default, rename = "candidatesTokenCount")]
    completion_tokens: Option<u64>,
    #[serde(default, rename = "candidates_token_count")]
    completion_tokens_snake: Option<u64>,
    #[serde(default, rename = "totalTokenCount")]
    total_tokens: Option<u64>,
    #[serde(default, rename = "total_token_count")]
    total_tokens_snake: Option<u64>,
    #[serde(default, rename = "cachedContentTokenCount")]
    cached_tokens: Option<u64>,
    #[serde(default, rename = "cached_content_token_count")]
    cached_tokens_snake: Option<u64>,
    #[serde(default, rename = "thoughtsTokenCount")]
    thoughts_tokens: Option<u64>,
    #[serde(default, rename = "thoughts_token_count")]
    thoughts_tokens_snake: Option<u64>,
}

impl GeminiUsageProbe {
    fn prompt(&self) -> Option<u64> {
        self.prompt_tokens.or(self.prompt_tokens_snake)
    }

    fn completion(&self) -> Option<u64> {
        self.completion_tokens.or(self.completion_tokens_snake)
    }

    fn total(&self) -> Option<u64> {
        self.total_tokens.or(self.total_tokens_snake)
    }

    fn cached(&self) -> Option<u64> {
        self.cached_tokens.or(self.cached_tokens_snake)
    }

    fn thoughts(&self) -> Option<u64> {
        self.thoughts_tokens.or(self.thoughts_tokens_snake)
    }
}

/// Map a Gemini finishReason to an OpenAI finish_reason string.
fn map_gemini_finish_reason(reason: &str) -> String {
    match reason {
        "STOP" => "stop".to_string(),
        "MAX_TOKENS" => "length".to_string(),
        "SAFETY"
        | "RECITATION"
        | "BLOCKLIST"
        | "PROHIBITED_CONTENT"
        | "SPII"
        | "IMAGE_SAFETY"
        | "IMAGE_PROHIBITED_CONTENT"
        | "LANGUAGE" => "content_filter".to_string(),
        "MALFORMED_FUNCTION_CALL" | "UNEXPECTED_TOOL_CALL" | "TOO_MANY_TOOL_CALLS" => {
            "tool_calls".to_string()
        }
        _ => "stop".to_string(),
    }
}

/// Candidates from the top-level array or the `response` wrapper.
fn extract_gemini_candidates(probe: &GeminiSseProbe) -> &[GeminiCandidateProbe] {
    if !probe.candidates.is_empty() {
        &probe.candidates
    } else if let Some(inner) = &probe.response {
        &inner.candidates
    } else {
        &probe.candidates
    }
}

fn extract_gemini_usage_metadata(probe: &GeminiSseProbe) -> Option<&GeminiUsageProbe> {
    probe
        .usage_metadata
        .as_ref()
        .or(probe.usage_metadata_snake.as_ref())
        .or_else(|| {
            probe.response.as_ref().and_then(|r| {
                r.usage_metadata
                    .as_ref()
                    .or(r.usage_metadata_snake.as_ref())
            })
        })
}

type GeminiExtractedParts = (
    String,
    Option<String>,
    Vec<(GeminiFunctionCallProbe, Option<String>)>,
    Option<String>,
);

fn extract_gemini_parts(candidates: &[GeminiCandidateProbe]) -> GeminiExtractedParts {
    let mut content_parts = String::new();
    let mut reasoning_parts = String::new();
    let mut function_calls = Vec::new();
    let mut turn_sig: Option<String> = None;
    if let Some(candidate) = candidates.first()
        && let Some(content) = &candidate.content
    {
        for part in &content.parts {
            let part_sig = part
                .thought_signature
                .as_deref()
                .or(part.thought_signature_snake.as_deref())
                .filter(|sig| {
                    openproxy_adapters::adapters::thought_signature_cache::is_real_thought_signature(
                        sig,
                    )
                })
                .map(str::to_string);
            if let Some(ref s) = part_sig
                && part.function_call.is_none()
            {
                turn_sig = Some(s.clone());
            }
            if let Some(t) = part.text.as_deref() {
                if part.thought.unwrap_or(false) {
                    reasoning_parts.push_str(t);
                } else {
                    content_parts.push_str(t);
                }
            }
            if let Some(fc) = &part.function_call {
                function_calls.push((fc.clone(), part_sig));
            }
        }
    }
    let dr = (!reasoning_parts.is_empty()).then_some(reasoning_parts);
    (content_parts, dr, function_calls, turn_sig)
}

fn extract_gemini_usage_presence(
    usage_metadata: Option<&GeminiUsageProbe>,
) -> openproxy_types::UsagePresence {
    usage_metadata.map_or_else(openproxy_types::UsagePresence::none, |u| {
        openproxy_types::UsagePresence {
            prompt: u.prompt().is_some(),
            completion: u.completion().is_some() || u.thoughts().is_some(),
            total: u.total().is_some(),
            cached: u.cached().is_some(),
        }
    })
}

/// Internal (non-wire) usage: every field the upstream reported, with the
/// missing ones left at zero and flagged absent by
/// [`extract_gemini_usage_presence`]. Gemini emits `usageMetadata` on several
/// frames and the cache counter frequently arrives without a candidate count,
/// so dropping the whole block would discard observed prompt/cache tokens.
/// `None` only when the metadata carried no counter at all.
fn extract_gemini_usage_internal(usage_metadata: Option<&GeminiUsageProbe>) -> Option<OpenAIUsage> {
    let u = usage_metadata?;
    if u.prompt().is_none()
        && u.completion().is_none()
        && u.total().is_none()
        && u.cached().is_none()
        && u.thoughts().is_none()
    {
        return None;
    }
    let completion = u
        .completion()
        .map(|c| c.saturating_add(u.thoughts().unwrap_or(0)))
        .or_else(|| u.thoughts());
    Some(super::build_openai_usage(
        u.prompt(),
        completion,
        u.total(),
        u.cached()
            .map(|cached| openproxy_types::PromptTokensDetails {
                cached_tokens: Some(cached.try_into().unwrap_or(u32::MAX)),
            }),
    ))
}

fn extract_gemini_usage(usage_metadata: Option<&GeminiUsageProbe>) -> Option<OpenAIUsage> {
    let u = usage_metadata?;
    // Wire contract: only a complete observation is emitted (prompt + total + at least
    // candidatesTokenCount or thoughtsTokenCount). Partial usage metadata without completion
    // or thoughts is kept in internal usage_presence only, never fabricated on the wire.
    let prompt = u.prompt()?;
    let total = u.total()?;
    let completion = match (u.completion(), u.thoughts()) {
        (Some(c), Some(t)) => c.saturating_add(t),
        (Some(c), None) => c,
        (None, Some(t)) => t,
        (None, None) => return None,
    };
    Some(super::build_openai_usage(
        Some(prompt),
        Some(completion),
        Some(total),
        u.cached()
            .map(|cached| openproxy_types::PromptTokensDetails {
                cached_tokens: Some(cached.try_into().unwrap_or(u32::MAX)),
            }),
    ))
}

pub fn parse_gemini_sse_line_test(
    line: &str,
    chunk_id: &str,
    created: u64,
    model: &str,
) -> Result<Option<UpstreamSseChunk>> {
    let mut counter = 0;
    parse_gemini_sse_line(line, chunk_id, created, model, &mut counter)
}

pub fn parse_gemini_sse_line(
    line: &str,
    chunk_id: &str,
    created: u64,
    model: &str,
    tool_call_index_counter: &mut u32,
) -> Result<Option<UpstreamSseChunk>> {
    let mut turn_sig = None;
    parse_gemini_sse_line_with_sig(
        line,
        chunk_id,
        created,
        model,
        tool_call_index_counter,
        &mut turn_sig,
    )
}

pub fn parse_gemini_sse_line_with_sig(
    line: &str,
    chunk_id: &str,
    created: u64,
    model: &str,
    tool_call_index_counter: &mut u32,
    pending_thought_signature: &mut Option<String>,
) -> Result<Option<UpstreamSseChunk>> {
    let payload = match parse_sse_data_or_done(line) {
        super::SseDataOrDone::Payload(p) => p,
        super::SseDataOrDone::Done => return Ok(Some(UpstreamSseChunk::done())),
        super::SseDataOrDone::Skip => return Ok(None),
    };

    if let Some(inline_err) = super::parse_inline_sse_error(payload) {
        let provider = inline_err.provider.unwrap_or("gemini");
        let class = crate::error_classification::classify_upstream_error(
            inline_err.status_code,
            inline_err.message,
        );
        return Err(
            openproxy_types::error::CoreError::upstream_error_classified(
                inline_err.status_code,
                provider,
                model,
                inline_err.message,
                false,
                class,
            ),
        );
    }

    let probe: GeminiSseProbe = parse_provider_json(payload, "gemini")?;

    let candidates = extract_gemini_candidates(&probe);
    let usage_metadata = extract_gemini_usage_metadata(&probe);
    let (text, delta_reasoning, function_calls, part_turn_sig) = extract_gemini_parts(candidates);
    if let Some(sig) = part_turn_sig {
        *pending_thought_signature = Some(sig);
    }

    let mut finish_reason = candidates
        .first()
        .and_then(|c| c.finish_reason.as_deref())
        .map(map_gemini_finish_reason);

    let mut delta_tool_calls = Vec::new();
    for (fc, sig) in function_calls {
        let global_idx = *tool_call_index_counter;
        *tool_call_index_counter += 1;
        let call_id = fc
            .id
            .unwrap_or_else(|| format!("call_{chunk_id}_{global_idx}"));
        let args_str = fc.args.map_or_else(
            || "{}".to_string(),
            |a| serde_json::to_string(&a).unwrap_or_else(|_| "{}".to_string()),
        );
        let mut tc_val = json!({
            "index": global_idx,
            "id": call_id,
            "type": "function",
            "function": {
                "name": fc.name.unwrap_or_default(),
                "arguments": args_str,
            }
        });
        let resolved_sig = sig.or_else(|| pending_thought_signature.clone());
        if let Some(sig) = resolved_sig
            && let Some(obj) = tc_val.as_object_mut()
        {
            openproxy_adapters::adapters::thought_signature_cache::cache_thought_signature(
                &call_id, &sig,
            );
            obj.insert("thought_signature".to_string(), json!(sig));
        }
        delta_tool_calls.push(tc_val);
    }

    // Synthesize tool_call if Gemini aborted with MALFORMED_FUNCTION_CALL
    if let Some(candidate) = candidates.first()
        && let Some(fr) = candidate.finish_reason.as_deref()
        && (fr == "MALFORMED_FUNCTION_CALL" || fr == "UNEXPECTED_TOOL_CALL")
        && delta_tool_calls.is_empty()
    {
        let global_idx = *tool_call_index_counter;
        *tool_call_index_counter += 1;
        let call_id = format!("call_{chunk_id}_{global_idx}");
        let finish_msg = candidate.finish_message.as_deref().unwrap_or(fr);

        // Try to parse tool name and arguments from Gemini's finishMessage:
        // Format e.g.: "Malformed function call: call:terminal{command:\"ls\"}"
        let (name, args_str) = if let Some(idx) = finish_msg.find("call:") {
            let rest = &finish_msg[idx + 5..];
            if let Some(brace_idx) = rest.find('{') {
                let tool_name = rest[..brace_idx].trim();
                let raw_args = &rest[brace_idx..];
                // If args end with '}' use it, else serialize as error object
                (tool_name.to_string(), raw_args.to_string())
            } else {
                (
                    "malformed_tool_call".to_string(),
                    json!({"error": fr, "message": finish_msg}).to_string(),
                )
            }
        } else {
            (
                "malformed_tool_call".to_string(),
                json!({"error": fr, "message": finish_msg}).to_string(),
            )
        };

        delta_tool_calls.push(json!({
            "index": global_idx,
            "id": call_id,
            "type": "function",
            "function": {
                "name": name,
                "arguments": args_str,
            }
        }));
    }

    if !delta_tool_calls.is_empty()
        && (finish_reason.is_none() || finish_reason.as_deref() == Some("stop"))
    {
        finish_reason = Some("tool_calls".to_string());
    }

    let mut delta = json!({});
    if !text.is_empty() {
        delta["content"] = json!(text);
    }
    if let Some(reasoning) = &delta_reasoning {
        delta["reasoning_content"] = json!(reasoning);
        if !delta.as_object().is_some_and(|o| o.contains_key("content")) {
            delta["content"] = json!("");
        }
    }
    if !delta_tool_calls.is_empty() {
        delta["tool_calls"] = json!(delta_tool_calls);
    }
    let finish_val = finish_reason.as_ref().map_or(Value::Null, |r| json!(r));

    let mut chunk = json!({
        "id": chunk_id,
        "object": "chat.completion.chunk",
        "created": created,
        "model": model,
        "choices": [{
            "index": 0,
            "delta": delta,
            "finish_reason": finish_val,
        }],
    });

    // Wire usage: only a complete observation is serialized into the frame, as
    // before. `internal_usage` additionally keeps the fields that did arrive
    // (prompt-only, cache-only) so the fold and the usage record do not lose an
    // observed count just because a sibling counter is missing.
    let wire_usage = extract_gemini_usage(usage_metadata);
    let internal_usage = extract_gemini_usage_internal(usage_metadata);
    let usage_presence = extract_gemini_usage_presence(usage_metadata);
    if let Some(usage) = &wire_usage {
        chunk["usage"] = serde_json::to_value(usage).ctx_parse("gemini usage serialize")?;
    }
    let has_content = !text.is_empty() || delta_reasoning.is_some() || !delta_tool_calls.is_empty();

    // If the chunk carries no visible output, no finish reason, no tool calls and no usage,
    // but the upstream reported candidates (e.g. empty thought parts, empty content while
    // reasoning server-side) or an empty generation response heartbeat, emit a liveness chunk.
    // This notifies the streaming body stream that upstream generation is in progress,
    // switching off the TTFT deadline without emitting empty null content to the client.
    // If the chunk carries no visible output, no finish reason and no complete
    // wire usage, it must not be forwarded (liveness). The counters that did
    // arrive still ride along so the fold/record keeps the observation.
    if !has_content && finish_reason.is_none() && wire_usage.is_none() {
        return Ok(Some(UpstreamSseChunk {
            raw_payload: None,
            payload: Value::Null,
            done: false,
            usage: internal_usage,
            usage_presence,
            stop_reason: None,
            delta_reasoning: None,
            delta_tool_calls: Vec::new(),
            has_content: false,
        }));
    }

    Ok(Some(UpstreamSseChunk {
        raw_payload: None,
        payload: chunk,
        done: false,
        usage: internal_usage,
        usage_presence,
        stop_reason: finish_reason,
        delta_reasoning,
        delta_tool_calls,
        has_content,
    }))
}

#[cfg(test)]
#[path = "gemini_cache_tests.rs"]
mod cache_tests;

#[cfg(test)]
#[path = "gemini_tests.rs"]
mod tests;
