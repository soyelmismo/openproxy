//! BPE fallback accounting when the upstream does not report usage.
//!
//! Text is tokenized with a model-aware tokenizer registry: cl100k_base for
//! unknown families, o200k_base for OpenAI models, and the real public
//! tokenizer of each family (Anthropic npm claude.json, Kimi K2 tiktoken
//! vocab, Qwen3 / DeepSeek HF tokenizer.json) loaded from
//! `OPENPROXY_TOKENIZER_DIR`. This remains an estimate for chat/tool framing.
//! Upstream-reported usage is the authoritative count.
//! Media bytes are not text tokens; vision parts retain an explicit allowance.

use openproxy_types::message::OpenAIMessage;

fn count_json_value_tokens<T: serde::Serialize + ?Sized>(
    value: &T,
    family: ModelFamily,
    buf: &mut Vec<u8>,
) -> u32 {
    buf.clear();
    if serde_json::to_writer(&mut *buf, value).is_ok()
        && let Ok(s) = std::str::from_utf8(buf)
    {
        tokenizer::count_tokens_for_family(family, s)
    } else {
        0
    }
}

/// Estimate tokens for a single `OpenAIMessage` reusing an already-extracted
/// `extract_text_cow()` slice and a pre-resolved [`ModelFamily`].
pub(crate) fn estimate_single_message_tokens_with_text(
    msg: &OpenAIMessage,
    extracted_text: &str,
    family: ModelFamily,
) -> u32 {
    let mut total: u32 = 0;
    let has_tool_args = msg.tool_calls.as_ref().is_some_and(|calls| {
        calls.iter().any(|tc| {
            tc.get("function")
                .and_then(|f| f.get("arguments"))
                .and_then(serde_json::Value::as_str)
                .is_some()
        })
    });
    if has_tool_args {
        let text = message_content_to_text(msg);
        if !text.is_empty() {
            total = total.saturating_add(tokenizer::count_tokens_for_family(family, &text));
        }
    } else if !extracted_text.is_empty() {
        total = total.saturating_add(tokenizer::count_tokens_for_family(family, extracted_text));
    }
    if let Some(name) = &msg.name {
        total = total.saturating_add(tokenizer::count_tokens_for_family(family, name));
    }
    // Reasoning in historical assistant turns is part of the submitted
    // context, not just visible content. Aliases must not count twice.
    if let Some(reasoning) = msg
        .extra
        .get("reasoning_content")
        .or_else(|| msg.extra.get("reasoning"))
        .and_then(serde_json::Value::as_str)
    {
        total = total.saturating_add(tokenizer::count_tokens_for_family(family, reasoning));
    }
    if let Some(calls) = &msg.tool_calls {
        for call in calls {
            total = total.saturating_add(4);
            if let Some(name) = call
                .pointer("/function/name")
                .and_then(serde_json::Value::as_str)
            {
                total = total.saturating_add(tokenizer::count_tokens_for_family(family, name));
            }
        }
    }

    // Add standard image vision token allowance (~800 tokens per image part)
    if let Some(serde_json::Value::Array(parts)) = &msg.content {
        for part in parts {
            let is_image = part
                .get("type")
                .and_then(|v| v.as_str())
                .is_some_and(|t| t == "image_url" || t == "input_image" || t == "image")
                || part.get("image_url").is_some();
            if is_image {
                total = total.saturating_add(800);
            }
        }
    }

    // 4 tokens of role framing: <|im_start|>role\ncontent<|im_end|>\n.
    total.saturating_add(4)
}

/// Estimate tokens for a single `OpenAIMessage` using a pre-resolved
/// [`ModelFamily`] without cloning `content` when `tool_calls` is absent.
pub(crate) fn estimate_single_message_tokens_for_family(
    msg: &OpenAIMessage,
    family: ModelFamily,
) -> u32 {
    let cow = msg.extract_text_cow();
    estimate_single_message_tokens_with_text(msg, &cow, family)
}

fn estimate_prompt_tokens_for_family(messages: &[OpenAIMessage], family: ModelFamily) -> u32 {
    let mut total: u32 = 0;
    for msg in messages {
        total = total.saturating_add(estimate_single_message_tokens_for_family(msg, family));
    }
    total
}

/// Estimate prompt tokens from string and array-of-parts (Anthropic-style
/// `[{type:"text",text:"..."}]`) content across every message role, plus 4
/// tokens of framing overhead per message (`<|im_start|>role\n...<|im_end|>`).
/// Image parts (base64 or URLs) are billed standard vision tiles (~800 tokens)
/// instead of counting raw base64 characters.
pub fn estimate_prompt_tokens(messages: &[OpenAIMessage], model: Option<&str>) -> u32 {
    let family = model.map_or(ModelFamily::Fallback, family_for_model);
    estimate_prompt_tokens_for_family(messages, family)
}

/// Request-level fallback includes tool definitions and structured-output
/// schemas, which are prompt context even though they are outside messages.
/// Generation controls (temperature, max_tokens, model) are not prompt text.
/// `model_override` carries the resolved upstream model id when it differs
/// from `request.model` (e.g. combo names map to their real target model).
///
/// This entry point is the offline/reference estimate: it may render the
/// pinned Qwen template. Dispatcher call sites that know the resolved rail
/// must use [`estimate_request_prompt_tokens_for_rail`] so a template is only
/// used on a rail that sends the request body unchanged.
pub fn estimate_request_prompt_tokens(
    request: &openproxy_types::OpenAIRequest,
    model_override: Option<&str>,
) -> u32 {
    estimate_request_prompt_tokens_inner(request, model_override, PromptRail::OpenAiChat)
}

/// Whether the resolved upstream rail forwards the OpenAI chat body unchanged
/// (`OpenAiChat`) or rewrites it (`Translated`: Kiro, Anthropic, Gemini,
/// Responses, Devin, CommandCode, …).
///
/// The pinned Qwen3-Coder-Next template is only a faithful description of the
/// prompt when the upstream receives the roles/tools/tool_calls we render. On
/// translated rails it stays a reference number, never a claim of the real
/// upstream prompt, so the caller keeps the clearly-estimated heuristic.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PromptRail {
    OpenAiChat,
    Translated,
}

pub fn estimate_request_prompt_tokens_for_rail(
    request: &openproxy_types::OpenAIRequest,
    model_override: Option<&str>,
    rail: PromptRail,
) -> u32 {
    estimate_request_prompt_tokens_inner(request, model_override, rail)
}

fn estimate_request_prompt_tokens_inner(
    request: &openproxy_types::OpenAIRequest,
    model_override: Option<&str>,
    rail: PromptRail,
) -> u32 {
    let model = model_override.or(Some(request.model.as_str()));
    let family = model.map_or(ModelFamily::Fallback, family_for_model);

    // Qwen3-Coder-Next has a pinned, reproducible chat template. Counting the
    // rendered prompt once (roles, tool definitions, tool calls and the
    // generation prompt) is materially closer to the upstream prompt than
    // summing per-message heuristics. It is only used when:
    //   * the exact Qwen tokenizer is loaded,
    //   * the model id is the pinned canonical one (`not-qwen3-coder-next-*`
    //     must not match),
    //   * the rail forwards the OpenAI body unchanged, and
    //   * the template represents everything in the request
    //     (`functions`/`response_format` have no template slot; skipping them
    //     silently would undercount, so the heuristic below counts them).
    let template_cannot_represent_request = ["functions", "response_format"].iter().any(|key| {
        request
            .extra
            .get(*key)
            .is_some_and(|value| !value.is_null())
    });
    if rail == PromptRail::OpenAiChat
        && !template_cannot_represent_request
        && let Some(model) = model
        && crate::prompt_template::is_qwen3_coder_next(model)
        && has_family_tokenizer(model)
        && let Ok(rendered) = crate::prompt_template::render_qwen3_coder_next_prompt(
            &request.messages,
            request.tools.as_deref(),
        )
    {
        let tokens = tokenizer::count_tokens_for_family(family, &rendered);
        if tokens > 0 {
            return tokens;
        }
    }

    let mut total = estimate_prompt_tokens_for_family(&request.messages, family);
    let mut json_buf: Vec<u8> = Vec::new();
    if let Some(tools) = request.tools.as_ref().filter(|tools| !tools.is_empty()) {
        total = total.saturating_add(count_json_value_tokens(tools, family, &mut json_buf));
    }
    for key in ["functions", "response_format"] {
        if let Some(schema) = request.extra.get(key).filter(|value| !value.is_null()) {
            total = total.saturating_add(count_json_value_tokens(schema, family, &mut json_buf));
        }
    }
    total
}

/// Cheap prompt-size hint for TTFT bucketing. It deliberately avoids the
/// tokenizer registry and any allocation: the latency predictor only needs
/// the logarithmic bucket (<1k, 1-4k, 4-16k, ...), never a billing-grade
/// count. Text is approximated as `ascii/4 + non_ascii` code points; media
/// parts keep the same explicit ~800-token allowance as the exact estimate.
///
/// Degenerate inputs (e.g. 20k repetitions of one character) can overestimate
/// by one bucket because BPE merges long runs; the error is conservative
/// (wider/slower bucket) and never affects reported usage.
pub fn estimate_prompt_tokens_bucket_hint(messages: &[OpenAIMessage]) -> u32 {
    let mut total: u32 = 0;
    for msg in messages {
        total = total.saturating_add(4);
        match &msg.content {
            Some(serde_json::Value::String(text)) => {
                total = total.saturating_add(approx_text_tokens(text));
            }
            Some(serde_json::Value::Array(parts)) => {
                for part in parts {
                    let is_image = part
                        .get("type")
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|t| {
                            matches!(
                                t,
                                "image_url" | "input_image" | "image" | "input_audio" | "audio"
                            )
                        })
                        || part.get("image_url").is_some();
                    if is_image {
                        total = total.saturating_add(800);
                    } else if let Some(text) = part.get("text").and_then(serde_json::Value::as_str)
                    {
                        total = total.saturating_add(approx_text_tokens(text));
                    } else if let Some(text) =
                        part.get("content").and_then(serde_json::Value::as_str)
                    {
                        total = total.saturating_add(approx_text_tokens(text));
                    }
                }
            }
            _ => {}
        }
        if let Some(name) = &msg.name {
            total = total.saturating_add(approx_text_tokens(name));
        }
        if let Some(reasoning) = msg
            .extra
            .get("reasoning_content")
            .or_else(|| msg.extra.get("reasoning"))
            .and_then(serde_json::Value::as_str)
        {
            total = total.saturating_add(approx_text_tokens(reasoning));
        }
        if let Some(calls) = &msg.tool_calls {
            for call in calls {
                total = total.saturating_add(4);
                if let Some(name) = call
                    .pointer("/function/name")
                    .and_then(serde_json::Value::as_str)
                {
                    total = total.saturating_add(approx_text_tokens(name));
                }
                if let Some(args) = call
                    .pointer("/function/arguments")
                    .and_then(serde_json::Value::as_str)
                {
                    total = total.saturating_add(approx_text_tokens(args));
                }
            }
        }
    }
    total
}

/// Allocation-free token approximation used only for latency buckets.
fn approx_text_tokens(text: &str) -> u32 {
    let mut ascii: usize = 0;
    let mut non_ascii: usize = 0;
    for byte in text.bytes() {
        if byte < 0x80 {
            ascii += 1;
        } else if byte & 0xC0 != 0x80 {
            non_ascii += 1;
        }
    }
    u32::try_from(ascii.div_ceil(4) + non_ascii).unwrap_or(u32::MAX)
}

/// Estimate completion tokens from a text string.
pub fn estimate_completion_tokens(text: &str, model: Option<&str>) -> u32 {
    if text.is_empty() {
        return 0;
    }
    count_tokens_for_model(model, text)
}

/// Estimate completion tokens from a response body JSON value: OpenAI
/// `choices[].message` / `choices[].delta` (`content`, `reasoning_content` /
/// `reasoning`, `tool_calls`), Anthropic `content` blocks (`text`, `thinking`,
/// `tool_use`), Gemini `candidates[].content.parts` (`text`, `functionCall`),
/// or a bare string.
pub fn estimate_completion_tokens_from_body(body: &serde_json::Value, model: Option<&str>) -> u32 {
    let family = model.map_or(ModelFamily::Fallback, family_for_model);
    let mut total_tokens = 0u32;
    let mut found_structured = false;
    let mut json_buf: Vec<u8> = Vec::new();

    // 1. OpenAI shape: choices[].message or choices[].delta
    if let Some(choices) = body.get("choices").and_then(|c| c.as_array()) {
        for choice in choices {
            let msg = choice.get("message").or_else(|| choice.get("delta"));
            if let Some(msg) = msg {
                found_structured = true;
                if let Some(content) = msg.get("content") {
                    if let Some(s) = content.as_str()
                        && !s.is_empty()
                    {
                        total_tokens += tokenizer::count_tokens_for_family(family, s);
                    } else if let Some(parts) = content.as_array() {
                        for part in parts {
                            if let Some(s) = part.get("text").and_then(|t| t.as_str())
                                && !s.is_empty()
                            {
                                total_tokens += tokenizer::count_tokens_for_family(family, s);
                            }
                        }
                    }
                }

                let reasoning = msg
                    .get("reasoning_content")
                    .or_else(|| msg.get("reasoning"))
                    .and_then(|r| r.as_str());
                if let Some(r) = reasoning
                    && !r.is_empty()
                {
                    total_tokens += tokenizer::count_tokens_for_family(family, r);
                }

                if let Some(tool_calls) = msg.get("tool_calls").and_then(|tc| tc.as_array()) {
                    for tc in tool_calls {
                        // 4 tokens of framing overhead per tool call
                        total_tokens += 4;
                        if let Some(func) = tc.get("function") {
                            if let Some(name) = func.get("name").and_then(|n| n.as_str()) {
                                total_tokens += tokenizer::count_tokens_for_family(family, name);
                            }
                            if let Some(args) = func.get("arguments") {
                                if let Some(s) = args.as_str() {
                                    total_tokens += tokenizer::count_tokens_for_family(family, s);
                                } else if !args.is_null() {
                                    total_tokens +=
                                        count_json_value_tokens(args, family, &mut json_buf);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    // 2. Anthropic shape: content: [ { type: "text", text: ... }, { type: "tool_use", ... } ]
    if let Some(content) = body.get("content").and_then(|c| c.as_array()) {
        for block in content {
            found_structured = true;
            let block_type = block.get("type").and_then(|t| t.as_str()).unwrap_or("");
            match block_type {
                "text" => {
                    if let Some(s) = block.get("text").and_then(|t| t.as_str())
                        && !s.is_empty()
                    {
                        total_tokens += tokenizer::count_tokens_for_family(family, s);
                    }
                }
                "thinking" => {
                    if let Some(s) = block.get("thinking").and_then(|t| t.as_str())
                        && !s.is_empty()
                    {
                        total_tokens += tokenizer::count_tokens_for_family(family, s);
                    }
                }
                "tool_use" => {
                    total_tokens += 4;
                    if let Some(name) = block.get("name").and_then(|n| n.as_str()) {
                        total_tokens += tokenizer::count_tokens_for_family(family, name);
                    }
                    if let Some(input) = block.get("input") {
                        if let Some(s) = input.as_str() {
                            total_tokens += tokenizer::count_tokens_for_family(family, s);
                        } else if !input.is_null() {
                            total_tokens += count_json_value_tokens(input, family, &mut json_buf);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    // Gemini shape: candidates[].content.parts[]
    if let Some(candidates) = body.get("candidates").and_then(|c| c.as_array()) {
        for cand in candidates {
            if let Some(parts) = cand.pointer("/content/parts").and_then(|p| p.as_array()) {
                found_structured = true;
                for part in parts {
                    if let Some(text) = part.get("text").and_then(|t| t.as_str())
                        && !text.is_empty()
                    {
                        total_tokens += tokenizer::count_tokens_for_family(family, text);
                    }
                    if let Some(call) = part.get("functionCall") {
                        total_tokens += 4;
                        if let Some(name) = call.get("name").and_then(|n| n.as_str()) {
                            total_tokens += tokenizer::count_tokens_for_family(family, name);
                        }
                        if let Some(args) = call.get("args") {
                            total_tokens += count_json_value_tokens(args, family, &mut json_buf);
                        }
                    }
                }
            }
        }
    }

    if !found_structured && let Some(text) = body.as_str() {
        total_tokens = tokenizer::count_tokens_for_family(family, text);
    }

    total_tokens
}

/// Count ordinary text with cl100k_base — the fallback for families without
/// a pinned, verified public tokenizer (Gemini, unknown models, and versions
/// of a known family that were never verified against the pinned artifact).
pub(super) fn count_tokens_cl100k(text: &str) -> u32 {
    u32::try_from(
        tiktoken_rs::cl100k_base_singleton()
            .encode_ordinary(text)
            .len(),
    )
    .unwrap_or(u32::MAX)
}

/// Concatenated text of an `OpenAIMessage`: `extract_text()` plus the
/// `tool_calls[].function.arguments` JSON string when present.
pub fn message_content_to_text(msg: &OpenAIMessage) -> String {
    let mut text = msg.extract_text();

    if let Some(ref tool_calls) = msg.tool_calls {
        for tc in tool_calls {
            if let Some(args) = tc
                .get("function")
                .and_then(|f| f.get("arguments"))
                .and_then(|v| v.as_str())
            {
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(args);
            }
        }
    }

    text
}

// ===== Model-aware tokenizer registry =====

mod family;
#[cfg(test)]
#[path = "../../tests/unit/token_estimate__tests.rs"]
mod tests;
mod tokenizer;

pub use family::ModelFamily;
pub use family::family_for_model;
pub(crate) use family::{model_segment, starts_with_canonical};
pub use tokenizer::{count_tokens_for_model, has_family_tokenizer, validate_tokenizer_assets};
