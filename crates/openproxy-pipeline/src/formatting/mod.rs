use crate::PipelineRequest;
use openproxy_types::ResultExt;
use openproxy_types::error::CoreError;
use openproxy_types::models::Model;
use openproxy_types::{OpenAIMessage, OpenAIRequestView, TargetFormat};
use serde_json::Value;

mod anthropic_cache;
pub mod media;
pub mod responses;
pub use responses::ResponsesFormatter;

pub trait TargetFormatter: Send + Sync {
    fn format_request(
        &self,
        req: &PipelineRequest,
        model: &Model,
        messages_ref: &[OpenAIMessage],
        stream: bool,
        adapter: &openproxy_adapters::adapters::ProviderAdapterEnum,
    ) -> Result<bytes::Bytes, CoreError>;

    /// Formats a request applying scalar policy overrides without deep-cloning
    /// `OpenAIRequest` when the formatter supports borrowed views.
    fn format_request_with_overrides(
        &self,
        req: &PipelineRequest,
        model: &Model,
        messages_ref: &[OpenAIMessage],
        stream: bool,
        adapter: &openproxy_adapters::adapters::ProviderAdapterEnum,
        overrides: crate::policy::PolicyRequestOverrides<'_>,
    ) -> Result<bytes::Bytes, CoreError> {
        if overrides.is_empty() {
            return self.format_request(req, model, messages_ref, stream, adapter);
        }
        let mut patched_req = req.clone();
        let mut openai = (*req.openai_request).clone();
        if let Some(max_tokens) = overrides.max_tokens {
            openai.max_tokens = Some(max_tokens);
        }
        if let Some(effort) = overrides.thinking_effort {
            openai
                .extra
                .insert("reasoning_effort".to_string(), serde_json::json!(effort));
            openai.extra.remove("thinking_effort");
            openai.extra.remove("reasoningEffort");
            openai.extra.remove("reasoning");
        }
        patched_req.openai_request = std::sync::Arc::new(openai);
        self.format_request(&patched_req, model, messages_ref, stream, adapter)
    }
}

pub struct OpenaiFormatter;
impl OpenaiFormatter {
    fn format_request_inner(
        req: &PipelineRequest,
        model: &Model,
        messages_ref: &[OpenAIMessage],
        stream: bool,
        adapter: &openproxy_adapters::adapters::ProviderAdapterEnum,
        overrides: crate::policy::PolicyRequestOverrides<'_>,
    ) -> Result<bytes::Bytes, CoreError> {
        let mut view = OpenAIRequestView::new(
            &req.openai_request,
            model.model_id.as_str(),
            messages_ref,
            stream,
        );
        if let Some(max_tokens) = overrides.max_tokens {
            view.max_tokens = Some(max_tokens);
        }
        if let Some(effort) = overrides.thinking_effort {
            let extra = view.extra.to_mut();
            extra.insert(
                "reasoning_effort".to_string(),
                Value::String(effort.to_string()),
            );
            extra.remove("thinking_effort");
            extra.remove("reasoningEffort");
            extra.remove("reasoning");
        }
        let needs_normalization = view.messages.iter().any(message_needs_openai_normalization);
        if needs_normalization {
            view.messages = std::borrow::Cow::Owned(
                view.messages.iter().map(normalize_openai_message).collect(),
            );
        }
        if let Some(ref tools) = view.tools {
            let mut sanitized_tools: Vec<Value> = Vec::with_capacity(tools.len());
            for t in tools.iter() {
                let mut clean = t.clone();
                if let Some(obj) = clean.as_object_mut() {
                    obj.remove("cache_control");
                }
                crate::schema_sanitizer::sanitize_tool_parameters(&mut clean);
                sanitized_tools.push(clean);
            }
            view.tools = Some(std::borrow::Cow::Owned(sanitized_tools));
        }
        const OPENAI_CHAT_DISALLOWED_EXTRA: &[&str] = &[
            "disabled",
            "prompt_cache_key",
            "prompt_cache_retention",
            "instructions",
            "input",
            "previous_response_id",
            "store",
            "background",
            "truncation",
            "cache_control",
        ];
        for key in OPENAI_CHAT_DISALLOWED_EXTRA {
            if view.extra.contains_key(*key) {
                view.extra.to_mut().remove(*key);
            }
        }
        // User-defined OpenAI-compatible targets accept extensions to the Chat
        // schema. Pass those through instead of collapsing a reasoning object
        // (or false) into a single effort value. Built-in targets retain their
        // existing normalization; Responses input is translated at ingress.
        if !matches!(
            adapter,
            openproxy_adapters::adapters::ProviderAdapterEnum::Custom(_)
        ) && view.extra.contains_key("reasoning")
            && let Some(reasoning_val) = view.extra.to_mut().remove("reasoning")
            && let Some(effort) = reasoning_val.get("effort").and_then(Value::as_str)
            && !view.extra.contains_key("reasoning_effort")
        {
            view.extra.to_mut().insert(
                "reasoning_effort".to_string(),
                Value::String(effort.to_string()),
            );
        }
        // If the client omitted max_tokens/max_completion_tokens, raise it to the
        // model's declared output ceiling (or combo's effective ceiling) so backends
        // don't truncate on small 4096 defaults.
        let client_has_max = view.max_tokens.is_some()
            || view.extra.contains_key("max_completion_tokens")
            || view.extra.contains_key("max_tokens");
        if !client_has_max
            && let Some(ceiling) = model
                .max_output_tokens
                .filter(|&v| v > 0)
                .map(|v| v.min(i64::from(u32::MAX)) as u32)
        {
            view.max_tokens = Some(ceiling);
        }
        // Emit `stream_options.include_usage = true` directly during serialization
        // (or drop `stream_options` when non-streaming) so `enforce_stream_body`
        // hits its zero-DOM fast path in the common case.
        if stream {
            let already_has_usage = view
                .extra
                .get("stream_options")
                .and_then(Value::as_object)
                .and_then(|o| o.get("include_usage"))
                .and_then(Value::as_bool)
                == Some(true);
            if !already_has_usage {
                let extra = view.extra.to_mut();
                let mut options = match extra.remove("stream_options") {
                    Some(Value::Object(obj)) => obj,
                    _ => serde_json::Map::new(),
                };
                options.insert("include_usage".to_string(), Value::Bool(true));
                extra.insert("stream_options".to_string(), Value::Object(options));
            }
        } else if view.extra.contains_key("stream_options") {
            view.extra.to_mut().remove("stream_options");
        }
        adapter.normalize_openai_request(&mut view);
        serde_json::to_vec(&view)
            .map(bytes::Bytes::from)
            .ctx_parse("serialize openai request")
    }
}

impl TargetFormatter for OpenaiFormatter {
    fn format_request(
        &self,
        req: &PipelineRequest,
        model: &Model,
        messages_ref: &[OpenAIMessage],
        stream: bool,
        adapter: &openproxy_adapters::adapters::ProviderAdapterEnum,
    ) -> Result<bytes::Bytes, CoreError> {
        Self::format_request_inner(
            req,
            model,
            messages_ref,
            stream,
            adapter,
            crate::policy::PolicyRequestOverrides::default(),
        )
    }

    fn format_request_with_overrides(
        &self,
        req: &PipelineRequest,
        model: &Model,
        messages_ref: &[OpenAIMessage],
        stream: bool,
        adapter: &openproxy_adapters::adapters::ProviderAdapterEnum,
        overrides: crate::policy::PolicyRequestOverrides<'_>,
    ) -> Result<bytes::Bytes, CoreError> {
        Self::format_request_inner(req, model, messages_ref, stream, adapter, overrides)
    }
}

/// Strips custom parameters specified per-provider in `extra_headers` (e.g. `X-OpenProxy-Strip-Params`)
/// from a fully-formatted upstream JSON body.
///
/// This is the single, format-agnostic choke point for parameter stripping: it runs once in the
/// target stage, AFTER the body has been formatted into its target dialect (OpenAI, Anthropic,
/// Gemini, Responses, …) and AFTER the provider adapter's `wrap_request_body`. Because it operates
/// on the final serialized body rather than on a typed intermediate, it works for every schema
/// without any per-provider or per-format hardcoding: each provider configures the keys to drop
/// via the `X-OpenProxy-Strip-Params` header and this function honors them uniformly.
pub fn strip_provider_configured_params_from_body(
    body: bytes::Bytes,
    extra_headers: &[(String, String)],
) -> Result<bytes::Bytes, CoreError> {
    strip_provider_configured_params_from_body_zdr(body, extra_headers, false)
}

pub fn strip_provider_configured_params_from_body_zdr(
    body: bytes::Bytes,
    extra_headers: &[(String, String)],
    zdr: bool,
) -> Result<bytes::Bytes, CoreError> {
    let has_strip_config = extra_headers.iter().any(|(k, _)| {
        k.eq_ignore_ascii_case("x-openproxy-strip-params")
            || k.eq_ignore_ascii_case("x-strip-params")
    });
    if !has_strip_config {
        return Ok(body);
    }
    crate::zdr_guard::patch_json_request_body_zdr(body, zdr, |obj| {
        for (k, v) in extra_headers {
            if k.eq_ignore_ascii_case("x-openproxy-strip-params")
                || k.eq_ignore_ascii_case("x-strip-params")
            {
                for param in v.split(',') {
                    let clean = param.trim();
                    if !clean.is_empty()
                        && let Some(mut removed) = obj.remove(clean)
                        && zdr
                    {
                        openproxy_types::zdr::zeroize_json_value(&mut removed);
                    }
                }
            }
        }
    })
}

fn message_needs_openai_normalization(m: &OpenAIMessage) -> bool {
    if m.extra.contains_key("cache_control") {
        return true;
    }
    if message_has_conflicting_reasoning(m) {
        return true;
    }
    if m.role == "assistant"
        && let Some(Value::String(s)) = &m.content
        && s.trim().is_empty()
    {
        return true;
    }
    if m.role == "developer" {
        return true;
    }
    if m.role == "tool" && m.name.is_some() {
        return true;
    }
    if m.name.as_deref().is_some_and(|n| {
        n.is_empty()
            || n.len() > 64
            || !n
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    }) {
        return true;
    }
    if matches!(m.role.as_str(), "assistant" | "system" | "tool")
        && matches!(&m.content, Some(Value::Array(_) | Value::Object(_)))
    {
        return true;
    }
    // Any content array needs normalisation. The whole point is to rewrite
    // dialect-specific spellings (`input_image`, `document`, `input_video`)
    // into the canonical vocabulary every formatter reads, and media needs it
    // MORE than text does. The previous version returned early exactly when
    // media was present, so a multimodal message skipped the normaliser and
    // reached the target still speaking its own dialect — Gemini then dropped
    // the part and answered about an image it never received.
    if matches!(&m.content, Some(Value::Array(_))) {
        return true;
    }
    if let Some(ref tcs) = m.tool_calls
        && tool_calls_need_normalization(tcs)
    {
        return true;
    }
    false
}

fn tool_calls_need_normalization(tool_calls: &[Value]) -> bool {
    tool_calls.iter().any(|tc| {
        let Some(func) = tc.get("function") else {
            return false;
        };
        match func.get("arguments") {
            Some(Value::String(s)) => {
                let trimmed = s.trim();
                trimmed.is_empty() || serde_json::from_str::<Value>(trimmed).is_err()
            }
            Some(Value::Object(_) | Value::Array(_)) => true,
            Some(_) => true,
            None => false,
        }
    })
}

pub fn sanitize_tool_call_arguments(args: &str) -> String {
    let trimmed = args.trim();
    if trimmed.is_empty() {
        return "{}".to_string();
    }
    if serde_json::from_str::<Value>(trimmed).is_ok() {
        return trimmed.to_string();
    }
    let mut de = serde_json::Deserializer::from_str(trimmed).into_iter::<Value>();
    if let Some(Ok(val)) = de.next() {
        return val.to_string();
    }
    let mut in_quote = false;
    let mut escaped = false;
    let mut stack = Vec::new();
    for ch in trimmed.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == '"' {
            in_quote = !in_quote;
        } else if !in_quote {
            match ch {
                '{' => stack.push('}'),
                '[' => stack.push(']'),
                '}' | ']' if stack.last() == Some(&ch) => {
                    stack.pop();
                }
                _ => {}
            }
        }
    }
    let mut repaired = trimmed.to_string();
    if in_quote {
        repaired.push('"');
    }
    while let Some(closing) = stack.pop() {
        repaired.push(closing);
    }
    if let Ok(val) = serde_json::from_str::<Value>(&repaired) {
        return val.to_string();
    }
    "{}".to_string()
}

fn sanitize_tool_calls(tool_calls: &[Value]) -> Vec<Value> {
    tool_calls
        .iter()
        .map(|tc| {
            let Some(obj) = tc.as_object() else {
                return tc.clone();
            };
            let mut new_obj = obj.clone();
            if let Some(func_val) = new_obj.get_mut("function")
                && let Some(func_obj) = func_val.as_object_mut()
                && let Some(args) = func_obj.get("arguments")
            {
                let sanitized = match args {
                    Value::String(s) => sanitize_tool_call_arguments(s),
                    Value::Object(_) | Value::Array(_) => args.to_string(),
                    _ => "{}".to_string(),
                };
                func_obj.insert("arguments".to_string(), Value::String(sanitized));
            }
            Value::Object(new_obj)
        })
        .collect()
}

/// Deduplicates reasoning fields in `extra`.
///
/// Algunos clientes reenvían el historial con `reasoning` y
/// `reasoning_content` a la vez. Upstreams como NVIDIA NIM rechazan el
/// cuerpo entero con un 400 de campo duplicado, así que nos quedamos con
/// `reasoning_content`, que es el nombre estándar, y descartamos `reasoning`.
///
/// Solo actúa cuando coexisten los dos. Un `reasoning` suelto se deja pasar
/// porque hay proveedores que únicamente entienden ese nombre.
pub(crate) fn dedupe_reasoning_fields(msg: &mut OpenAIMessage) {
    if msg.extra.contains_key("reasoning_content") {
        msg.extra.remove("reasoning");
    }
}

/// Checks whether an OpenAIMessage has conflicting reasoning fields that need deduplication.
pub(crate) fn message_has_conflicting_reasoning(msg: &OpenAIMessage) -> bool {
    msg.extra.contains_key("reasoning") && msg.extra.contains_key("reasoning_content")
}

/// Extracts reasoning content from an OpenAIMessage, looking in `extra` fields
/// (`reasoning_content`, `reasoning`, `thinking`) or within multipart `content`
/// array blocks of type `thinking` or `reasoning`.
pub(crate) fn extract_reasoning_content(msg: &OpenAIMessage) -> Option<String> {
    for key in &["reasoning_content", "reasoning", "thinking"] {
        if let Some(val) = msg.extra.get(*key) {
            match val {
                Value::String(s) if !s.is_empty() => return Some(s.clone()),
                Value::Array(arr) => {
                    let mut combined = String::new();
                    for item in arr {
                        if let Some(s) = item.as_str() {
                            combined.push_str(s);
                        } else if let Some(text) = item.get("text").and_then(Value::as_str) {
                            combined.push_str(text);
                        } else if let Some(thinking) = item.get("thinking").and_then(Value::as_str)
                        {
                            combined.push_str(thinking);
                        }
                    }
                    if !combined.is_empty() {
                        return Some(combined);
                    }
                }
                _ => {}
            }
        }
    }
    if let Some(Value::Array(parts)) = &msg.content {
        let mut combined = String::new();
        for p in parts {
            let p_type = p.get("type").and_then(Value::as_str);
            if matches!(p_type, Some("thinking" | "reasoning")) {
                if let Some(t) = p.get("thinking").and_then(Value::as_str) {
                    combined.push_str(t);
                } else if let Some(t) = p.get("text").and_then(Value::as_str) {
                    combined.push_str(t);
                }
            }
        }
        if !combined.is_empty() {
            return Some(combined);
        }
    }
    None
}

fn normalize_openai_message(m: &OpenAIMessage) -> OpenAIMessage {
    let mut patched = m.clone();
    patched.extra.remove("cache_control");
    dedupe_reasoning_fields(&mut patched);
    if patched.role == "developer" {
        patched.role = "system".to_string();
    }
    patched.sanitize_name();

    if let Some(ref tcs) = patched.tool_calls {
        patched.tool_calls = Some(sanitize_tool_calls(tcs));
    }

    if patched.role == "assistant"
        && let Some(Value::String(ref s)) = patched.content
        && s.trim().is_empty()
    {
        patched.content = None;
    }

    if matches!(patched.role.as_str(), "assistant" | "system" | "tool")
        && matches!(&patched.content, Some(Value::Array(_) | Value::Object(_)))
    {
        patched.content = Some(Value::String(patched.extract_text()));
    } else if let Some(Value::Array(parts)) = &patched.content {
        let has_media = parts.iter().any(|p| {
            p.get("type").and_then(|v| v.as_str()).is_some_and(|t| {
                matches!(
                    t,
                    "image_url"
                        | "input_image"
                        | "input_audio"
                        | "input_video"
                        | "video_url"
                        | "image"
                        | "video"
                        | "audio"
                        | "file"
                        | "input_file"
                        | "document"
                )
            })
        });
        if !has_media {
            patched.content = Some(Value::String(patched.extract_text()));
        } else {
            // Rewrite every media part to the canonical Chat Completions
            // vocabulary. A part that keeps the dialect it arrived in (an
            // `input_image` from a Responses client, an Anthropic `document`)
            // is silently dropped by target formatters that only know their own
            // spelling, and the model then answers about media it never got.
            let canonical = media::canonical_media_parts(parts);
            if canonical.is_empty() {
                patched.content = Some(Value::String(patched.extract_text()));
            } else {
                patched.content = Some(Value::Array(canonical));
            }
        }
    }
    patched
}
pub struct AnthropicFormatter;
impl AnthropicFormatter {
    fn format_request_inner(
        req: &PipelineRequest,
        model: &Model,
        messages_ref: &[OpenAIMessage],
        stream: bool,
        max_tokens_override: Option<u32>,
    ) -> Result<bytes::Bytes, CoreError> {
        let mut anthro = crate::translation::openai_to_anthropic(
            &req.openai_request,
            model.model_id.as_str(),
            messages_ref,
            stream,
        );
        if let Some(max_tokens) = max_tokens_override {
            anthro.max_tokens = max_tokens;
        }
        let client_supplied_max_tokens = max_tokens_override.is_some()
            || req.openai_request.max_tokens.is_some()
            || req
                .openai_request
                .extra
                .get("max_completion_tokens")
                .and_then(Value::as_u64)
                .is_some();

        // Anthropic makes max_tokens mandatory, so the translator falls back to
        // DEFAULT_MAX_TOKENS (4096) when the client omits it. When the model row
        // declares its true ceiling and the client didn't pin one, raise the
        // emitted max_tokens to it directly on the typed struct.
        if !client_supplied_max_tokens
            && let Some(ceiling) = model
                .max_output_tokens
                .filter(|&v| v > 0)
                .map(|v| v.min(i64::from(u32::MAX)) as u32)
            && anthro.max_tokens < ceiling
        {
            anthro.max_tokens = ceiling;
        }

        anthropic_cache::apply_typed_anthropic_cache_control(&mut anthro, 4);

        serde_json::to_vec(&anthro)
            .map(bytes::Bytes::from)
            .ctx_parse("serialize anthropic request")
    }
}

impl TargetFormatter for AnthropicFormatter {
    fn format_request(
        &self,
        req: &PipelineRequest,
        model: &Model,
        messages_ref: &[OpenAIMessage],
        stream: bool,
        _adapter: &openproxy_adapters::adapters::ProviderAdapterEnum,
    ) -> Result<bytes::Bytes, CoreError> {
        Self::format_request_inner(req, model, messages_ref, stream, None)
    }

    fn format_request_with_overrides(
        &self,
        req: &PipelineRequest,
        model: &Model,
        messages_ref: &[OpenAIMessage],
        stream: bool,
        adapter: &openproxy_adapters::adapters::ProviderAdapterEnum,
        overrides: crate::policy::PolicyRequestOverrides<'_>,
    ) -> Result<bytes::Bytes, CoreError> {
        if overrides.thinking_effort.is_none() {
            return Self::format_request_inner(
                req,
                model,
                messages_ref,
                stream,
                overrides.max_tokens,
            );
        }
        let mut patched_req = req.clone();
        let mut openai = (*req.openai_request).clone();
        if let Some(max_tokens) = overrides.max_tokens {
            openai.max_tokens = Some(max_tokens);
        }
        if let Some(effort) = overrides.thinking_effort {
            openai
                .extra
                .insert("reasoning_effort".to_string(), serde_json::json!(effort));
            openai.extra.remove("thinking_effort");
            openai.extra.remove("reasoningEffort");
            openai.extra.remove("reasoning");
        }
        patched_req.openai_request = std::sync::Arc::new(openai);
        self.format_request(&patched_req, model, messages_ref, stream, adapter)
    }
}

pub struct GenericFormatter {
    pub format_spec: TargetFormat,
}

impl TargetFormatter for GenericFormatter {
    fn format_request(
        &self,
        req: &PipelineRequest,
        model: &Model,
        messages_ref: &[OpenAIMessage],
        stream: bool,
        adapter: &openproxy_adapters::adapters::ProviderAdapterEnum,
    ) -> Result<bytes::Bytes, CoreError> {
        adapter.format_request(
            self.format_spec,
            &req.openai_request,
            &model.model_id,
            messages_ref,
            stream,
        )
    }
}

static GEMINI_FORMATTER: GenericFormatter = GenericFormatter {
    format_spec: TargetFormat::Gemini,
};

static DEVIN_FORMATTER: GenericFormatter = GenericFormatter {
    format_spec: TargetFormat::Devin,
};

pub fn get_formatter(target_format: TargetFormat) -> &'static dyn TargetFormatter {
    match target_format {
        TargetFormat::Openai
        | TargetFormat::Atomesus
        | TargetFormat::CommandCodeGo
        | TargetFormat::SystemOne => &OpenaiFormatter,
        // Devin goes through `adapter.format_request`: the adapter emits the
        // request carrier (full OpenAI request + effective messages), which
        // `wrap_request_body` then encodes into the Connect-RPC protobuf
        // envelope once the resolved account token is available.
        TargetFormat::Devin => &DEVIN_FORMATTER,
        TargetFormat::Anthropic => &AnthropicFormatter,
        TargetFormat::Gemini => &GEMINI_FORMATTER,
        TargetFormat::Responses => &responses::ResponsesFormatter,
    }
}

#[cfg(test)]
pub(crate) use responses::*;

#[cfg(test)]
pub(crate) use serde_json::json;

#[cfg(test)]
#[path = "../../tests/unit/formatting__test_helpers.rs"]
mod test_helpers;

#[cfg(test)]
#[path = "../../tests/unit/formatting__general_tests.rs"]
mod general_tests;

#[cfg(test)]
#[path = "../../tests/unit/formatting__responses_tests.rs"]
mod responses_tests;

#[cfg(test)]
#[path = "../../tests/unit/formatting__tool_calls_tests.rs"]
mod tool_calls_tests;

#[cfg(test)]
#[path = "../../tests/unit/formatting__strip_params_tests.rs"]
mod strip_params_tests;
