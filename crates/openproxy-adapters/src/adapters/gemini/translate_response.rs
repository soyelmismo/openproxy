use super::types::GeminiResponse;
use openproxy_types::ResultExt;

crate::define_jump_map! {
    /// O(1) jump-map for translating Gemini finish reasons to OpenAI finish reasons.
    pub fn map_gemini_finish_reason(reason: &str) -> &'static str {
        "STOP" => "stop",
        "MAX_TOKENS" => "length",
        "SAFETY"
        | "RECITATION"
        | "BLOCKLIST"
        | "PROHIBITED_CONTENT"
        | "SPII"
        | "IMAGE_SAFETY"
        | "IMAGE_PROHIBITED_CONTENT"
        | "LANGUAGE" => "content_filter",
        "MALFORMED_FUNCTION_CALL" | "UNEXPECTED_TOOL_CALL" | "TOO_MANY_TOOL_CALLS" => "tool_calls",
        _ => "stop",
    }
}

pub fn gemini_to_openai(resp: &GeminiResponse) -> openproxy_types::OpenAIResponse {
    let candidates = if !resp.candidates.is_empty() {
        &resp.candidates
    } else if let Some(inner) = &resp.response {
        &inner.candidates
    } else {
        &resp.candidates
    };

    let candidate = candidates.first();

    let (content, reasoning) = candidate
        .and_then(|c| c.content.as_ref())
        .map(|c| {
            let mut text_out = String::new();
            let mut reasoning_out = String::new();
            for p in &c.parts {
                if p.thought == Some(true) {
                    if let Some(t) = &p.text {
                        reasoning_out.push_str(t);
                    }
                } else if let Some(t) = &p.text {
                    text_out.push_str(t);
                }
            }
            (text_out, reasoning_out)
        })
        .unwrap_or_default();

    static GEMINI_CALL_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

    let mut tool_calls = Vec::new();
    if let Some(c) = candidate
        && let Some(content_probe) = &c.content
    {
        let turn_sig = content_probe.parts.iter().find_map(|p| {
            p.thought_signature
                .as_deref()
                .filter(|s| crate::adapters::thought_signature_cache::is_real_thought_signature(s))
                .map(str::to_string)
        });
        for (idx, p) in content_probe.parts.iter().enumerate() {
            if let Some(fc) = &p.function_call {
                let call_id = fc.id.clone().unwrap_or_else(|| {
                    let ts = chrono::Utc::now().timestamp_millis();
                    let seq = GEMINI_CALL_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    format!("call_gemini_{ts}_{seq}_{idx}")
                });
                let args_str = if fc.args.is_null() {
                    "{}".to_string()
                } else {
                    serde_json::to_string(&fc.args).unwrap_or_else(|_| "{}".to_string())
                };
                let mut tc_obj = serde_json::json!({
                    "id": call_id,
                    "type": "function",
                    "function": {
                        "name": fc.name,
                        "arguments": args_str,
                    }
                });
                let effective_sig = p
                    .thought_signature
                    .as_deref()
                    .filter(|s| {
                        crate::adapters::thought_signature_cache::is_real_thought_signature(s)
                    })
                    .map(str::to_string)
                    .or_else(|| turn_sig.clone());
                if let Some(sig) = effective_sig
                    && let Some(obj) = tc_obj.as_object_mut()
                {
                    crate::adapters::thought_signature_cache::cache_thought_signature(
                        &call_id, &sig,
                    );
                    obj.insert(
                        "thought_signature".to_string(),
                        serde_json::Value::String(sig),
                    );
                }
                tool_calls.push(tc_obj);
            }
        }
    }

    let tool_calls_opt = if tool_calls.is_empty() {
        None
    } else {
        Some(tool_calls)
    };

    let mut finish_reason = candidate
        .and_then(|c| c.finish_reason.as_deref())
        .map(map_gemini_finish_reason)
        .map(String::from);

    if tool_calls_opt.is_some()
        && (finish_reason.is_none() || finish_reason.as_deref() == Some("stop"))
    {
        finish_reason = Some("tool_calls".to_string());
    }

    let content_val = if content.is_empty() {
        if tool_calls_opt.is_some() {
            None
        } else {
            Some(serde_json::Value::String(String::new()))
        }
    } else {
        Some(serde_json::Value::String(content))
    };

    let usage_metadata = resp.usage_metadata.as_ref().or_else(|| {
        resp.response
            .as_ref()
            .and_then(|inner| inner.usage_metadata.as_ref())
    });

    let usage = usage_metadata.map(|u| openproxy_types::OpenAIUsage {
        prompt_tokens: u.prompt_token_count,
        completion_tokens: u
            .candidates_token_count
            .saturating_add(u.thoughts_token_count.unwrap_or(0)),
        total_tokens: u.total_token_count,
        prompt_tokens_details: u.cached_content_token_count.map(|c| {
            openproxy_types::message::PromptTokensDetails {
                cached_tokens: Some(c),
            }
        }),
    });

    openproxy_types::OpenAIResponse {
        id: format!("gemini-{}", chrono::Utc::now().timestamp_millis()),
        object: "chat.completion".to_string(),
        created: chrono::Utc::now().timestamp() as u64,
        model: String::new(),
        choices: vec![openproxy_types::OpenAIChoice {
            index: 0,
            message: {
                let mut extra = serde_json::Map::new();
                if !reasoning.is_empty() {
                    extra.insert(
                        "reasoning_content".to_string(),
                        serde_json::Value::String(reasoning),
                    );
                }
                openproxy_types::OpenAIMessage {
                    role: "assistant".to_string(),
                    content: content_val,
                    name: None,
                    tool_call_id: None,
                    tool_calls: tool_calls_opt,
                    extra,
                }
            },
            finish_reason,
        }],
        usage,
    }
}

/// Deserialize a Gemini response JSON value into an OpenAIResponse.
pub fn deserialize_gemini_response(
    response_body: &serde_json::Value,
) -> std::result::Result<openproxy_types::OpenAIResponse, openproxy_types::error::CoreError> {
    let gemini_resp: GeminiResponse =
        <GeminiResponse as serde::Deserialize>::deserialize(response_body)
            .ctx_parse("parse gemini response")?;
    Ok(gemini_to_openai(&gemini_resp))
}
