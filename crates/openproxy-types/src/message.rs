use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

impl_string_enum! {
    /// Output wire format the upstream model natively speaks.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Hash)]
    #[serde(rename_all = "lowercase")]
    pub enum TargetFormat {
        Openai => "openai",
        Anthropic => "anthropic",
        Gemini => "gemini",
        Responses => "responses",
        Atomesus => "atomesus",
        CommandCodeGo => "commandcodego",
        SystemOne => "systemone",
        Devin => "devin",
    }
    core_error: "target_format"
}

use std::borrow::Cow;

/// Detailed descriptor of a target wire format for API introspection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetFormatDescriptor {
    pub id: TargetFormat,
    pub name: Cow<'static, str>,
    pub label: Cow<'static, str>,
    pub endpoint: Option<Cow<'static, str>>,
    pub description: Cow<'static, str>,
}

impl TargetFormat {
    pub const ALL: &'static [Self] = &[
        Self::Openai,
        Self::Responses,
        Self::Anthropic,
        Self::Gemini,
        Self::SystemOne,
        Self::Atomesus,
        Self::CommandCodeGo,
        Self::Devin,
    ];

    #[inline]
    pub const fn descriptor(&self) -> TargetFormatDescriptor {
        match self {
            Self::Openai => TargetFormatDescriptor {
                id: Self::Openai,
                name: Cow::Borrowed("OpenAI Chat Completions"),
                label: Cow::Borrowed("OpenAI Chat Completions (/v1/chat/completions)"),
                endpoint: Some(Cow::Borrowed("/v1/chat/completions")),
                description: Cow::Borrowed("Standard OpenAI chat completions API wire format"),
            },
            Self::Responses => TargetFormatDescriptor {
                id: Self::Responses,
                name: Cow::Borrowed("OpenAI Responses"),
                label: Cow::Borrowed("OpenAI Responses (/v1/responses)"),
                endpoint: Some(Cow::Borrowed("/v1/responses")),
                description: Cow::Borrowed("OpenAI Responses API wire format"),
            },
            Self::Anthropic => TargetFormatDescriptor {
                id: Self::Anthropic,
                name: Cow::Borrowed("Anthropic Messages"),
                label: Cow::Borrowed("Anthropic Messages (/v1/messages)"),
                endpoint: Some(Cow::Borrowed("/v1/messages")),
                description: Cow::Borrowed("Anthropic Claude Messages API wire format"),
            },
            Self::Gemini => TargetFormatDescriptor {
                id: Self::Gemini,
                name: Cow::Borrowed("Google Gemini"),
                label: Cow::Borrowed("Google Gemini (generateContent)"),
                endpoint: Some(Cow::Borrowed("v1beta/models/...:generateContent")),
                description: Cow::Borrowed("Google Gemini REST API generateContent wire format"),
            },
            Self::SystemOne => TargetFormatDescriptor {
                id: Self::SystemOne,
                name: Cow::Borrowed("SystemOne Decision"),
                label: Cow::Borrowed("SystemOne (Decision / Fast Engine)"),
                endpoint: Some(Cow::Borrowed("/v1/decisions")),
                description: Cow::Borrowed("SystemOne fast decision engine wire format"),
            },
            Self::Atomesus => TargetFormatDescriptor {
                id: Self::Atomesus,
                name: Cow::Borrowed("Atomesus"),
                label: Cow::Borrowed("Atomesus"),
                endpoint: None,
                description: Cow::Borrowed("Atomesus upstream wire format"),
            },
            Self::CommandCodeGo => TargetFormatDescriptor {
                id: Self::CommandCodeGo,
                name: Cow::Borrowed("CommandCodeGo"),
                label: Cow::Borrowed("CommandCodeGo"),
                endpoint: None,
                description: Cow::Borrowed("CommandCode Go bridge wire format"),
            },
            Self::Devin => TargetFormatDescriptor {
                id: Self::Devin,
                name: Cow::Borrowed("Devin"),
                label: Cow::Borrowed("Devin (Connect-RPC)"),
                endpoint: None,
                description: Cow::Borrowed("Devin Connect-RPC protobuf wire format"),
            },
        }
    }

    pub fn all_descriptors() -> Vec<TargetFormatDescriptor> {
        Self::ALL.iter().map(|fmt| fmt.descriptor()).collect()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenAIMessage {
    /// "system" | "user" | "assistant" | "tool" | "function" | "developer"
    pub role: String,
    #[serde(default, deserialize_with = "deserialize_optional_content")]
    pub content: Option<serde_json::Value>,
    #[serde(
        default,
        deserialize_with = "deserialize_optional_name",
        skip_serializing_if = "Option::is_none"
    )]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<Vec<serde_json::Value>>,
    #[serde(default, flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

/// Extracts text from an optional JSON content value without allocating when content is a plain string.
pub fn extract_content_text_cow(content: &Option<serde_json::Value>) -> std::borrow::Cow<'_, str> {
    match content {
        Some(Value::String(s)) => std::borrow::Cow::Borrowed(s.as_str()),
        Some(Value::Array(parts)) => match parts.as_slice() {
            [] => Cow::Borrowed(""),
            [single] => extract_content_part_text_cow(single),
            many => {
                let mut out = Cow::Borrowed("");
                for part in many {
                    let chunk = extract_content_part_text_cow(part);
                    if chunk.is_empty() {
                        continue;
                    }
                    if out.is_empty() {
                        out = chunk;
                    } else {
                        out.to_mut().push_str(&chunk);
                    }
                }
                out
            }
        },
        Some(Value::Null) | None => std::borrow::Cow::Borrowed(""),
        Some(value) => std::borrow::Cow::Owned(value.to_string()),
    }
}

/// Extracts text from an optional JSON content value, handling string, multipart array, null, etc.
pub fn extract_content_text(content: &Option<serde_json::Value>) -> String {
    extract_content_text_cow(content).into_owned()
}

/// Returns `true` when a multimodal content part represents media (image, audio,
/// video, or file/document) rather than plain text.
pub fn is_media_content_part(part: &serde_json::Value) -> bool {
    if let Some(part_type) = part.get("type").and_then(Value::as_str)
        && matches!(
            part_type,
            "image_url"
                | "input_image"
                | "image"
                | "input_audio"
                | "audio"
                | "input_video"
                | "video_url"
                | "video"
                | "file"
                | "input_file"
                | "document"
        )
    {
        return true;
    }
    part.get("image_url").is_some()
        || part.get("video_url").is_some()
        || part.get("input_audio").is_some()
        || part.get("file").is_some()
}

/// Extracts text from a single content part JSON value without allocating when
/// the part already carries a borrowed string field.
pub fn extract_content_part_text_cow(part: &serde_json::Value) -> std::borrow::Cow<'_, str> {
    if let Some(text) = part.get("text").and_then(Value::as_str) {
        return std::borrow::Cow::Borrowed(text);
    }
    if let Some(content) = part.get("content").and_then(Value::as_str) {
        return std::borrow::Cow::Borrowed(content);
    }
    if let Some(thinking) = part.get("thinking").and_then(Value::as_str) {
        return std::borrow::Cow::Borrowed(thinking);
    }
    if let Some(reasoning) = part.get("reasoning").and_then(Value::as_str) {
        return std::borrow::Cow::Borrowed(reasoning);
    }

    // Ignore media parts in text extraction so base64 payloads don't inflate
    // estimated text tokens by hundreds of thousands.
    if is_media_content_part(part) {
        return std::borrow::Cow::Borrowed("");
    }

    match part {
        Value::String(s) => std::borrow::Cow::Borrowed(s.as_str()),
        Value::Null => std::borrow::Cow::Borrowed(""),
        Value::Bool(_) | Value::Number(_) | Value::Array(_) | Value::Object(_) => {
            std::borrow::Cow::Owned(part.to_string())
        }
    }
}

/// Extracts text from a single content part JSON value.
pub fn extract_content_part_text(part: &serde_json::Value) -> String {
    extract_content_part_text_cow(part).into_owned()
}

impl OpenAIMessage {
    /// Extracts a direct string slice if the message content is a plain string.
    /// Returns `None` if content is `None`, `Null`, or structured (e.g. array of parts).
    pub fn extract_text_lossless(&self) -> Option<&str> {
        self.content.as_ref().and_then(|c| c.as_str())
    }

    /// Extracts all text content from the message as a `Cow<str>`, avoiding
    /// heap allocation if the message is a plain string.
    pub fn extract_text_cow(&self) -> std::borrow::Cow<'_, str> {
        extract_content_text_cow(&self.content)
    }

    /// Extracts all text content from the message, handling both plain strings
    /// and multipart arrays (e.g. `[{"type": "text", "text": "..."}]` or `[{"content": "..."}]`).
    /// Returns an empty string if content is `None` or `Null`.
    pub fn extract_text(&self) -> String {
        self.extract_text_cow().into_owned()
    }

    /// Sanitizes the `name` field according to OpenAI API validation:
    /// - Strips `name` from `tool` role messages (OpenAI uses `tool_call_id`).
    /// - For other roles, enforces `^[a-zA-Z0-9_-]{1,64}$`.
    pub fn sanitize_name(&mut self) {
        self.extra.remove("name");
        self.name = sanitize_message_name(&self.role, self.name.as_deref());
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenAIResponse {
    pub id: String,
    /// "chat.completion"
    pub object: String,
    pub created: u64,
    pub model: String,
    pub choices: Vec<OpenAIChoice>,
    pub usage: Option<OpenAIUsage>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenAIChoice {
    pub index: u32,
    pub message: OpenAIMessage,
    pub finish_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptTokensDetails {
    pub cached_tokens: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenAIUsage {
    /// Missing fields deserialize as zero so a partial upstream usage block
    /// (for example prompt+total without completion) does not reject the
    /// whole response. `UsagePresence` records which fields actually arrived;
    /// callers must use that to distinguish an explicit zero from absence.
    #[serde(default)]
    pub prompt_tokens: u32,
    #[serde(default)]
    pub completion_tokens: u32,
    #[serde(default)]
    pub total_tokens: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt_tokens_details: Option<PromptTokensDetails>,
}

/// Per-field presence of an upstream usage block. `true` means the field was
/// present in the upstream payload, even when its value was an explicit zero.
/// This is parsed once, next to the usage object, and carried through
/// merge/record/fold; it is never reconstructed from a reserialized body.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UsagePresence {
    pub prompt: bool,
    pub completion: bool,
    pub total: bool,
    pub cached: bool,
}

impl UsagePresence {
    #[must_use]
    pub const fn none() -> Self {
        Self {
            prompt: false,
            completion: false,
            total: false,
            cached: false,
        }
    }

    /// Prompt and completion only; retained for the existing tests that model
    /// the historical OpenAI two-field contract.
    #[must_use]
    pub const fn both() -> Self {
        Self {
            prompt: true,
            completion: true,
            total: false,
            cached: false,
        }
    }

    #[must_use]
    pub const fn all() -> Self {
        Self {
            prompt: true,
            completion: true,
            total: true,
            cached: true,
        }
    }

    #[must_use]
    pub const fn merge(self, other: Self) -> Self {
        Self {
            prompt: self.prompt || other.prompt,
            completion: self.completion || other.completion,
            total: self.total || other.total,
            cached: self.cached || other.cached,
        }
    }

    #[must_use]
    pub const fn any(self) -> bool {
        self.prompt || self.completion || self.total || self.cached
    }
}

fn deserialize_optional_content<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<Value>, D::Error>
where
    D: Deserializer<'de>,
{
    Value::deserialize(deserializer).map(Some)
}

fn deserialize_optional_name<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<String>, D::Error>
where
    D: Deserializer<'de>,
{
    struct OptionalNameVisitor;

    impl<'de> serde::de::Visitor<'de> for OptionalNameVisitor {
        type Value = Option<String>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("an optional name string, number, or ignored JSON value")
        }

        fn visit_str<E>(self, v: &str) -> std::result::Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            let trimmed = v.trim();
            Ok((!trimmed.is_empty()).then(|| trimmed.to_string()))
        }

        fn visit_string<E>(self, v: String) -> std::result::Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            let trimmed = v.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else if trimmed.len() == v.len() {
                Ok(Some(v))
            } else {
                Ok(Some(trimmed.to_string()))
            }
        }

        fn visit_i64<E>(self, v: i64) -> std::result::Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            Ok(Some(v.to_string()))
        }

        fn visit_u64<E>(self, v: u64) -> std::result::Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            Ok(Some(v.to_string()))
        }

        fn visit_f64<E>(self, v: f64) -> std::result::Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            Ok(serde_json::Number::from_f64(v).map(|n| n.to_string()))
        }

        fn visit_none<E>(self) -> std::result::Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            Ok(None)
        }

        fn visit_unit<E>(self) -> std::result::Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            Ok(None)
        }

        fn visit_bool<E>(self, _v: bool) -> std::result::Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            Ok(None)
        }

        fn visit_some<D2>(self, deserializer: D2) -> std::result::Result<Self::Value, D2::Error>
        where
            D2: Deserializer<'de>,
        {
            deserializer.deserialize_any(self)
        }

        fn visit_seq<A>(self, mut seq: A) -> std::result::Result<Self::Value, A::Error>
        where
            A: serde::de::SeqAccess<'de>,
        {
            while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
            Ok(None)
        }

        fn visit_map<A>(self, mut map: A) -> std::result::Result<Self::Value, A::Error>
        where
            A: serde::de::MapAccess<'de>,
        {
            while map
                .next_entry::<serde::de::IgnoredAny, serde::de::IgnoredAny>()?
                .is_some()
            {}
            Ok(None)
        }
    }

    deserializer.deserialize_any(OptionalNameVisitor)
}

/// Sanitizes a message `name` field to conform to OpenAI API validation:
/// - Must match `^[a-zA-Z0-9_-]{1,64}$`.
/// - Role "tool" does not support `name` in OpenAI API (it uses `tool_call_id`).
pub fn sanitize_message_name(role: &str, name: Option<&str>) -> Option<String> {
    if role == "tool" {
        return None;
    }
    let raw = name?.trim();
    if raw.is_empty() {
        return None;
    }
    if !raw
        .chars()
        .any(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return None;
    }
    let sanitized: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(64)
        .collect();

    if sanitized.is_empty() {
        None
    } else {
        Some(sanitized)
    }
}

fn deserialize_string_or_vec<'de, D>(deserializer: D) -> Result<Option<Vec<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct StringOrVecVisitor;

    impl<'de> serde::de::Visitor<'de> for StringOrVecVisitor {
        type Value = Option<Vec<String>>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a string, a list of strings, or null")
        }

        fn visit_none<E>(self) -> Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            Ok(None)
        }

        fn visit_unit<E>(self) -> Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            Ok(None)
        }

        fn visit_some<D2>(self, deserializer: D2) -> Result<Self::Value, D2::Error>
        where
            D2: serde::Deserializer<'de>,
        {
            deserializer.deserialize_any(self)
        }

        fn visit_str<E>(self, v: &str) -> Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            Ok(Some(vec![v.to_string()]))
        }

        fn visit_string<E>(self, v: String) -> Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            Ok(Some(vec![v]))
        }

        fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
        where
            A: serde::de::SeqAccess<'de>,
        {
            let mut list = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(64));
            while let Some(elem) = seq.next_element::<String>()? {
                list.push(elem);
            }
            Ok(Some(list))
        }
    }

    deserializer.deserialize_option(StringOrVecVisitor)
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct OpenAIRequest {
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub messages: Vec<OpenAIMessage>,
    #[serde(
        default,
        deserialize_with = "deserialize_string_or_vec",
        skip_serializing_if = "Option::is_none"
    )]
    pub stop: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<serde_json::Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_k: Option<u32>,
    #[serde(default)]
    pub stream: bool,
}

#[derive(Serialize)]
pub struct OpenAIRequestView<'a> {
    pub model: &'a str,
    pub messages: std::borrow::Cow<'a, [OpenAIMessage]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop: &'a Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<std::borrow::Cow<'a, [serde_json::Value]>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_choice: &'a Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_k: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: &'a Option<String>,
    #[serde(flatten)]
    pub extra: std::borrow::Cow<'a, serde_json::Map<String, serde_json::Value>>,
    pub stream: bool,
}

impl<'a> OpenAIRequestView<'a> {
    pub fn new(
        req: &'a OpenAIRequest,
        model: &'a str,
        messages: &'a [OpenAIMessage],
        stream: bool,
    ) -> Self {
        Self {
            model,
            messages: std::borrow::Cow::Borrowed(messages),
            temperature: req.temperature,
            max_tokens: req.max_tokens,
            top_p: req.top_p,
            stop: &req.stop,
            tools: req.tools.as_deref().map(std::borrow::Cow::Borrowed),
            tool_choice: &req.tool_choice,
            top_k: req.top_k,
            user: &req.user,
            extra: std::borrow::Cow::Borrowed(&req.extra),
            stream,
        }
    }
}

/// Maps upstream stop reasons to canonical OpenAI finish reasons ("stop", "length", "tool_calls", "content_filter").
///
/// Returns canonical `"stop"`, `"length"`, `"tool_calls"`, or `"content_filter"` at zero runtime allocation.
/// Unknown or unmapped stop reasons default to `"stop"`.
#[inline]
pub const fn map_stop_reason_to_finish_reason(reason: &str) -> &'static str {
    match reason.as_bytes() {
        b"end_turn" | b"stop" | b"stop_sequence" | b"end" | b"complete" => "stop",
        b"max_tokens" | b"length" => "length",
        b"tool_use" | b"tool_call" | b"tool_calls" | b"toolUse" | b"toolCall" | b"toolCalls" => {
            "tool_calls"
        }
        b"content_filter" | b"safety" => "content_filter",
        _ => "stop",
    }
}

#[cfg(test)]
#[path = "../tests/unit/message_tests.rs"]
mod tests;
