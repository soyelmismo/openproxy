//! Prompt rendering for models whose official chat template is pinned and
//! reproducible.
//!
//! Only the Qwen3-Coder-Next template from the pinned Hugging Face revision
//! `a7fbcb5c0e12d62a448eaa0e260346bf5dcc0feb` is rendered. It is embedded in
//! the repository (6 KB) and its sha256 is recorded in
//! `assets/tokenizers/manifest.json`; the fetch script verifies it. No
//! template supplied by a request or by an upstream is ever executed.
//!
//! When a request contains media, an unparseable tool-call argument or an
//! unsupported content shape, rendering returns an error and the caller falls
//! back to the clearly-estimated per-message heuristic. Base64/media payloads
//! are never converted to text.

use std::sync::OnceLock;

use minijinja::{Environment, Value as JinjaValue};
use openproxy_types::message::OpenAIMessage;
use serde_json::{Value, json};

/// Pinned official Qwen3-Coder-Next chat template (HF revision a7fbcb5c).
pub(crate) const QWEN3_CODER_NEXT_TEMPLATE: &str =
    include_str!("../assets/tokenizers/qwen3-coder-next-a7fbcb5.chat_template.jinja");

/// sha256 of [`QWEN3_CODER_NEXT_TEMPLATE`], also recorded in the manifest.
pub(crate) const QWEN3_CODER_NEXT_TEMPLATE_SHA256: &str =
    "c79a833039a43602150cce0902403d6e376c50930c1b2a139b2964e1f0c322a0";

/// Maximum serialized prompt size we are willing to render. Larger requests
/// fall back to the cheap estimate instead of spending unbounded CPU/memory
/// on a template render.
const MAX_RENDER_INPUT_BYTES: usize = 2 * 1024 * 1024;
/// Maximum number of messages accepted for template rendering.
const MAX_RENDER_MESSAGES: usize = 4_096;
/// Maximum total tool calls across all messages accepted for template rendering.
const MAX_RENDER_TOOL_CALLS: usize = 1_024;
/// Maximum number of tool definitions accepted for template rendering.
const MAX_RENDER_TOOLS: usize = 256;
/// Maximum JSON nodes traversed while accounting input size.
const MAX_RENDER_JSON_NODES: usize = 32_768;
/// Maximum minijinja VM fuel per render to prevent pathological template CPU amplification.
const MAX_TEMPLATE_FUEL: u64 = 500_000;
/// Conservative per-message / per-tool-call / per-tool framing overhead in bytes.
const MESSAGE_FRAMING_OVERHEAD_BYTES: usize = 32;

fn add_input_bytes(input_bytes: &mut usize, delta: usize) -> Result<(), PromptRenderError> {
    *input_bytes = input_bytes.saturating_add(delta);
    if *input_bytes > MAX_RENDER_INPUT_BYTES {
        return Err(PromptRenderError::Oversized);
    }
    Ok(())
}

fn account_json_bytes(value: &Value, input_bytes: &mut usize) -> Result<(), PromptRenderError> {
    let mut stack = vec![value];
    let mut nodes = 0usize;
    while let Some(v) = stack.pop() {
        nodes = nodes.saturating_add(1);
        if nodes > MAX_RENDER_JSON_NODES {
            return Err(PromptRenderError::Oversized);
        }
        match v {
            Value::Null => add_input_bytes(input_bytes, 4)?,
            Value::Bool(_) => add_input_bytes(input_bytes, 5)?,
            Value::Number(_) => add_input_bytes(input_bytes, 16)?,
            Value::String(s) => add_input_bytes(input_bytes, s.len().saturating_add(2))?,
            Value::Array(items) => {
                add_input_bytes(input_bytes, items.len().saturating_add(2))?;
                for item in items {
                    stack.push(item);
                }
            }
            Value::Object(map) => {
                add_input_bytes(input_bytes, map.len().saturating_mul(2).saturating_add(2))?;
                for (k, val) in map {
                    add_input_bytes(input_bytes, k.len().saturating_add(3))?;
                    stack.push(val);
                }
            }
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PromptRenderError {
    /// Media (image/audio/video/file) is present: the official text template
    /// cannot represent it, and base64 must never be counted as text.
    UnsupportedMedia,
    /// A message content shape the template does not understand.
    UnsupportedContent,
    /// A tool call whose `arguments` is not a JSON object string.
    MalformedToolCall,
    /// The request is too large for a template render on the hot path.
    Oversized,
    /// The embedded template failed to compile/render (should be unreachable;
    /// treated as a fallback rather than a request failure).
    Template,
}

/// Returns true only for the model family whose official template is pinned.
/// A provider prefix is ignored (`kiro/qwen3-coder-next`), but the id must be
/// the canonical one: `not-qwen3-coder-next-unknown` must not match.
pub(crate) fn is_qwen3_coder_next(model: &str) -> bool {
    let lower = model.to_ascii_lowercase();
    let path_segment = lower.rsplit('/').next().unwrap_or(&lower);
    let last = crate::token_estimate::model_segment(path_segment);
    crate::token_estimate::starts_with_canonical(last, &["qwen3-coder-next", "qwen3-coder_next"])
}

fn template_environment() -> Result<&'static Environment<'static>, PromptRenderError> {
    static ENV: OnceLock<Result<Environment<'static>, ()>> = OnceLock::new();
    match ENV.get_or_init(|| {
        let mut env = Environment::new();
        env.set_fuel(Some(MAX_TEMPLATE_FUEL));
        env.add_template_owned("qwen3-coder-next", QWEN3_CODER_NEXT_TEMPLATE.to_string())
            .map_err(|_| ())?;
        Ok(env)
    }) {
        Ok(env) => Ok(env),
        Err(()) => Err(PromptRenderError::Template),
    }
}

/// Text-only content for the template. Arrays are joined with `\n`; media
/// parts make the render fail so the caller keeps the estimated fallback.
fn content_for_template(
    msg: &OpenAIMessage,
    input_bytes: &mut usize,
) -> Result<Value, PromptRenderError> {
    let text = match &msg.content {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => {
            add_input_bytes(input_bytes, s.len())?;
            s.clone()
        }
        Some(Value::Array(parts)) => {
            let mut texts = Vec::with_capacity(parts.len());
            for part in parts {
                if openproxy_types::message::is_media_content_part(part) {
                    return Err(PromptRenderError::UnsupportedMedia);
                }
                if let Some(text) = part.get("text").and_then(Value::as_str) {
                    add_input_bytes(input_bytes, text.len().saturating_add(1))?;
                    texts.push(text);
                } else if let Some(text) = part.get("content").and_then(Value::as_str) {
                    add_input_bytes(input_bytes, text.len().saturating_add(1))?;
                    texts.push(text);
                } else {
                    return Err(PromptRenderError::UnsupportedContent);
                }
            }
            texts.join("\n")
        }
        Some(_) => return Err(PromptRenderError::UnsupportedContent),
    };
    Ok(Value::String(text))
}

/// The Qwen template iterates `tool_call.arguments|items`, i.e. it expects a
/// mapping. OpenAI clients send a JSON *string*; parse it once here. Anything
/// that is not a JSON object is rejected instead of being guessed.
fn arguments_for_template(
    args: Option<&Value>,
    input_bytes: &mut usize,
) -> Result<Value, PromptRenderError> {
    match args {
        None | Some(Value::Null) => Ok(json!({})),
        Some(val @ Value::Object(_)) => {
            account_json_bytes(val, input_bytes)?;
            Ok(val.clone())
        }
        Some(Value::String(raw)) => {
            add_input_bytes(input_bytes, raw.len())?;
            let parsed: Value =
                serde_json::from_str(raw).map_err(|_| PromptRenderError::MalformedToolCall)?;
            if parsed.is_object() {
                Ok(parsed)
            } else {
                Err(PromptRenderError::MalformedToolCall)
            }
        }
        Some(_) => Err(PromptRenderError::MalformedToolCall),
    }
}

fn message_for_template(
    msg: &OpenAIMessage,
    input_bytes: &mut usize,
    total_tool_calls: &mut usize,
) -> Result<Value, PromptRenderError> {
    add_input_bytes(
        input_bytes,
        msg.role
            .len()
            .saturating_add(MESSAGE_FRAMING_OVERHEAD_BYTES),
    )?;
    let mut object = serde_json::Map::with_capacity(4);
    object.insert("role".to_string(), Value::String(msg.role.clone()));
    object.insert(
        "content".to_string(),
        content_for_template(msg, input_bytes)?,
    );
    if let Some(name) = &msg.name {
        add_input_bytes(input_bytes, name.len())?;
        object.insert("name".to_string(), Value::String(name.clone()));
    }
    if let Some(calls) = &msg.tool_calls {
        *total_tool_calls = total_tool_calls.saturating_add(calls.len());
        if *total_tool_calls > MAX_RENDER_TOOL_CALLS {
            return Err(PromptRenderError::Oversized);
        }
        let mut rendered_calls = Vec::with_capacity(calls.len());
        for call in calls {
            let function = call
                .get("function")
                .ok_or(PromptRenderError::MalformedToolCall)?;
            let name = function
                .get("name")
                .and_then(Value::as_str)
                .ok_or(PromptRenderError::MalformedToolCall)?;
            add_input_bytes(
                input_bytes,
                name.len().saturating_add(MESSAGE_FRAMING_OVERHEAD_BYTES),
            )?;
            if let Some(id) = call.get("id") {
                account_json_bytes(id, input_bytes)?;
            }
            let arguments = arguments_for_template(function.get("arguments"), input_bytes)?;
            let mut function_obj = serde_json::Map::with_capacity(2);
            function_obj.insert("name".to_string(), Value::String(name.to_string()));
            function_obj.insert("arguments".to_string(), arguments);
            let mut call_obj = serde_json::Map::with_capacity(3);
            if let Some(id) = call.get("id") {
                call_obj.insert("id".to_string(), id.clone());
            }
            call_obj.insert("type".to_string(), Value::String("function".to_string()));
            call_obj.insert("function".to_string(), Value::Object(function_obj));
            rendered_calls.push(Value::Object(call_obj));
        }
        object.insert("tool_calls".to_string(), Value::Array(rendered_calls));
    }
    Ok(Value::Object(object))
}

/// Render the pinned Qwen3-Coder-Next prompt, including the generation prompt.
///
/// `tools` is the OpenAI `tools` array (already validated by the request
/// parser). The rendered string includes roles, tool definitions, tool calls
/// and the final `<|im_start|>assistant\n` generation prompt.
pub(crate) fn render_qwen3_coder_next_prompt(
    messages: &[OpenAIMessage],
    tools: Option<&[Value]>,
) -> Result<String, PromptRenderError> {
    if messages.len() > MAX_RENDER_MESSAGES {
        return Err(PromptRenderError::Oversized);
    }
    let mut input_bytes = 0usize;
    let mut total_tool_calls = 0usize;
    let mut rendered_messages = Vec::with_capacity(messages.len());
    for msg in messages {
        rendered_messages.push(message_for_template(
            msg,
            &mut input_bytes,
            &mut total_tool_calls,
        )?);
    }
    if let Some(tools) = tools {
        if tools.len() > MAX_RENDER_TOOLS {
            return Err(PromptRenderError::Oversized);
        }
        for tool in tools {
            add_input_bytes(&mut input_bytes, MESSAGE_FRAMING_OVERHEAD_BYTES)?;
            account_json_bytes(tool, &mut input_bytes)?;
        }
    }
    let tools_value = tools.map_or_else(|| json!([]), |tools| Value::Array(tools.to_vec()));

    let context = json!({
        "messages": rendered_messages,
        "tools": tools_value,
        "add_generation_prompt": true,
    });
    let env = template_environment()?;
    let template = env
        .get_template("qwen3-coder-next")
        .map_err(|_| PromptRenderError::Template)?;
    let rendered = template
        .render(JinjaValue::from(minijinja::value::Serde(&context)))
        .map_err(|_| PromptRenderError::Template)?;
    Ok(rendered)
}

#[cfg(test)]
#[path = "../tests/unit/prompt_template.rs"]
mod tests;
