//! Zero-cost extension trait that re-shapes an OpenAI chat-completion
//! response into the OpenAI Responses envelope expected by
//! `POST /v1/responses` clients.
//!
//! Lives here rather than in `openproxy-types` because the conversion is
//! wire-format policy specific to the pipeline layer, and the types crate stays
//! pure data (AGENTS.md §2). Rationale in
//! `docs/specs/antigravity-gaps-p2.md` §3.3.4.

use openproxy_types::OpenAIResponse;
use serde_json::{Value, json};

/// Extension trait for [`OpenAIResponse`] that produces the wire shape
/// expected by the `/v1/responses` endpoint.
pub trait ResponseExt {
    /// Build the Responses-shaped JSON envelope from the internal chat-completion
    /// response. Pure; allocates a fresh `Value` (one `Vec` per choice + one
    /// `Value::Object`).
    fn to_responses_envelope(&self) -> Value;
}

impl ResponseExt for OpenAIResponse {
    fn to_responses_envelope(&self) -> Value {
        let mut output: Vec<Value> = Vec::new();

        for c in &self.choices {
            let reasoning = c
                .message
                .extra
                .get("reasoning_content")
                .or_else(|| c.message.extra.get("reasoning"))
                .or_else(|| c.message.extra.get("thinking"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty());

            if let Some(r_text) = reasoning {
                output.push(json!({
                    "id": format!("rs_{}", self.id),
                    "type": "reasoning",
                    "status": "completed",
                    "content": [{
                        "type": "reasoning_text",
                        "text": r_text
                    }],
                    "summary": []
                }));
            }

            let has_content = match &c.message.content {
                Some(Value::String(s)) => !s.is_empty(),
                Some(Value::Array(a)) => !a.is_empty(),
                Some(_) => true,
                None => false,
            };
            let has_tool_calls = c
                .message
                .tool_calls
                .as_ref()
                .is_some_and(|tc| !tc.is_empty());

            if has_content || !has_tool_calls {
                let content_val = match &c.message.content {
                    Some(Value::String(s)) => json!([{ "type": "output_text", "text": s }]),
                    Some(v) => json!([v.clone()]),
                    None => json!([]),
                };
                output.push(json!({
                    "id": format!("msg_{}", self.id),
                    "type": "message",
                    "status": "completed",
                    "role": c.message.role,
                    "content": content_val,
                }));
            }

            if let Some(tool_calls) = &c.message.tool_calls {
                for tc in tool_calls {
                    let call_id = tc
                        .get("id")
                        .or_else(|| tc.get("call_id"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let name = tc
                        .pointer("/function/name")
                        .or_else(|| tc.get("name"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    let arguments = tc
                        .pointer("/function/arguments")
                        .or_else(|| tc.get("arguments"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("{}");
                    output.push(json!({
                        "id": call_id,
                        "type": "function_call",
                        "status": "completed",
                        "call_id": call_id,
                        "name": name,
                        "arguments": arguments,
                    }));
                }
            }
        }

        let usage_val = self.usage.as_ref().map(|u| {
            let cached = u
                .prompt_tokens_details
                .as_ref()
                .and_then(|d| d.cached_tokens)
                .unwrap_or(0);
            json!({
                "input_tokens": u.prompt_tokens,
                "output_tokens": u.completion_tokens,
                "total_tokens": u.total_tokens,
                "prompt_tokens": u.prompt_tokens,
                "completion_tokens": u.completion_tokens,
                "input_tokens_details": {
                    "cached_tokens": cached,
                },
                "output_tokens_details": {
                    "reasoning_tokens": 0,
                },
            })
        });

        json!({
            "id": self.id,
            "object": "response",
            "status": "completed",
            "created": self.created,
            "created_at": self.created,
            "model": self.model,
            "output": output,
            "usage": usage_val,
        })
    }
}

#[cfg(test)]
#[path = "../tests/unit/response_ext.rs"]
mod tests;
