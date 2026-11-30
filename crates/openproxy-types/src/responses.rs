//! Wire types for the OpenAI Responses protocol surface that
//! openproxy exposes at `POST /v1/responses`.
//!
//! See `docs/specs/antigravity-gaps-p2.md` §3 (GAP-2) for the spec.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// `POST /v1/responses` request body: `input` items tagged with their `type`,
/// an `instructions` string prepended as a system message, and `tools` /
/// `tool_choice` passed through in the OpenAI function-calling shape.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResponsesRequest {
    pub model: String,
    #[serde(default)]
    pub instructions: Option<String>,
    #[serde(default, deserialize_with = "deserialize_responses_input")]
    pub input: Vec<ResponsesInputItem>,
    #[serde(default)]
    pub tools: Option<Vec<Value>>,
    #[serde(default)]
    pub tool_choice: Option<Value>,
    #[serde(default)]
    pub stream: bool,
    #[serde(default)]
    pub max_output_tokens: Option<u32>,
    #[serde(default)]
    pub temperature: Option<f32>,
    #[serde(default)]
    pub top_p: Option<f32>,
    /// Stored-response chain. Not implemented: logged as a warning and ignored.
    #[serde(default)]
    pub previous_response_id: Option<String>,
    /// Unknown fields pass through to upstreams that understand them.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Payload for [`ResponsesInputItem::Reasoning`], boxed to keep the enum compact.
#[derive(Debug, Clone, Serialize)]
pub struct ReasoningItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<Value>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ResponsesInputItem {
    Message {
        role: String,
        content: ResponsesContent,
    },
    /// Assistant function call, re-injected to restore tool-call state.
    FunctionCall {
        call_id: String,
        name: String,
        arguments: String,
    },
    /// Tool result, re-injected to restore tool results.
    FunctionCallOutput { call_id: String, output: String },
    /// Reasoning block, re-injected on multi-turn conversations.
    Reasoning(Box<ReasoningItem>),
    /// Item type this build does not know. Dropped with a debug log.
    Unknown,
}

fn value_into_string(v: Value) -> String {
    match v {
        Value::String(s) => s,
        other => other.to_string(),
    }
}

fn remove_string_field(map: &mut Map<String, Value>, key: &str) -> Option<String> {
    match map.remove(key) {
        Some(Value::String(s)) => Some(s),
        _ => None,
    }
}

fn parse_message_item(mut map: Map<String, Value>) -> ResponsesInputItem {
    let role = remove_string_field(&mut map, "role").unwrap_or_else(|| "user".to_string());
    let content = map
        .remove("content")
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_else(|| ResponsesContent::Plain(String::new()));
    ResponsesInputItem::Message { role, content }
}

fn parse_function_call_item(mut map: Map<String, Value>) -> ResponsesInputItem {
    let call_id = remove_string_field(&mut map, "call_id")
        .or_else(|| remove_string_field(&mut map, "id"))
        .unwrap_or_default();
    let name = remove_string_field(&mut map, "name").unwrap_or_default();
    let arguments = map
        .remove("arguments")
        .map(value_into_string)
        .unwrap_or_default();
    ResponsesInputItem::FunctionCall {
        call_id,
        name,
        arguments,
    }
}

fn parse_function_call_output_item(mut map: Map<String, Value>) -> ResponsesInputItem {
    let call_id = remove_string_field(&mut map, "call_id")
        .or_else(|| remove_string_field(&mut map, "id"))
        .unwrap_or_default();
    let output = map
        .remove("output")
        .map(value_into_string)
        .unwrap_or_default();
    ResponsesInputItem::FunctionCallOutput { call_id, output }
}

fn parse_reasoning_item(mut map: Map<String, Value>) -> ResponsesInputItem {
    map.remove("type");
    let id = map.remove("id").and_then(|v| match v {
        Value::String(s) => Some(s),
        _ => None,
    });
    let content = map.remove("content");
    let summary = map
        .remove("summary")
        .filter(|v| !v.is_null())
        .or_else(|| Some(Value::Array(Vec::new())));
    ResponsesInputItem::Reasoning(Box::new(ReasoningItem {
        id,
        content,
        summary,
        extra: map,
    }))
}

impl<'de> Deserialize<'de> for ResponsesInputItem {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = Value::deserialize(deserializer)?;
        Ok(match value {
            Value::String(s) => ResponsesInputItem::Message {
                role: "user".to_string(),
                content: ResponsesContent::Plain(s),
            },
            Value::Object(map) => match map.get("type").and_then(Value::as_str) {
                Some(t) if t.eq_ignore_ascii_case("message") => parse_message_item(map),
                Some(t) if t.eq_ignore_ascii_case("function_call") => parse_function_call_item(map),
                Some(t) if t.eq_ignore_ascii_case("function_call_output") => {
                    parse_function_call_output_item(map)
                }
                Some(t) if t.eq_ignore_ascii_case("reasoning") => parse_reasoning_item(map),
                Some(_) => ResponsesInputItem::Unknown,
                None => {
                    if map.get("role").and_then(Value::as_str).is_some() {
                        parse_message_item(map)
                    } else if map.contains_key("call_id") && map.contains_key("output") {
                        parse_function_call_output_item(map)
                    } else if (map.contains_key("call_id") || map.contains_key("id"))
                        && (map.contains_key("name") || map.contains_key("arguments"))
                    {
                        parse_function_call_item(map)
                    } else if map.contains_key("encrypted_content")
                        || (map.contains_key("summary")
                            && (map.contains_key("content") || map.contains_key("id")))
                    {
                        parse_reasoning_item(map)
                    } else {
                        ResponsesInputItem::Unknown
                    }
                }
            },
            _ => ResponsesInputItem::Unknown,
        })
    }
}

impl ResponsesInputItem {
    pub fn reasoning_id(&self) -> Option<&str> {
        match self {
            ResponsesInputItem::Reasoning(item) => item.id.as_deref(),
            _ => None,
        }
    }

    pub fn reasoning_encrypted_content(&self) -> Option<&str> {
        match self {
            ResponsesInputItem::Reasoning(item) => {
                item.extra.get("encrypted_content").and_then(Value::as_str)
            }
            _ => None,
        }
    }

    pub fn reasoning_summary(&self) -> Option<&Value> {
        match self {
            ResponsesInputItem::Reasoning(item) => item.summary.as_ref(),
            _ => None,
        }
    }

    pub fn reasoning_text(&self) -> Option<String> {
        match self {
            ResponsesInputItem::Reasoning(item) => {
                if let Some(text) = item.content.as_ref().and_then(extract_json_text) {
                    return Some(text);
                }
                if let Some(text) = item.summary.as_ref().and_then(extract_json_text) {
                    return Some(text);
                }
                if let Some(s) = item.extra.get("text").and_then(Value::as_str)
                    && !s.is_empty()
                {
                    return Some(s.to_string());
                }
                if let Some(s) = item.extra.get("reasoning_content").and_then(Value::as_str)
                    && !s.is_empty()
                {
                    return Some(s.to_string());
                }
                None
            }
            _ => None,
        }
    }
}

fn extract_json_text(val: &serde_json::Value) -> Option<String> {
    if let Some(s) = val.as_str()
        && !s.is_empty()
    {
        return Some(s.to_string());
    }
    if let Some(arr) = val.as_array() {
        let mut text = String::new();
        for item in arr {
            if let Some(s) = item.get("text").and_then(Value::as_str) {
                text.push_str(s);
            } else if let Some(s) = item.as_str() {
                text.push_str(s);
            }
        }
        if !text.is_empty() {
            return Some(text);
        }
    }
    None
}

pub fn deserialize_responses_input<'de, D>(
    deserializer: D,
) -> std::result::Result<Vec<ResponsesInputItem>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    struct InputVisitor;

    impl<'de> serde::de::Visitor<'de> for InputVisitor {
        type Value = Vec<ResponsesInputItem>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("a string or an array of input items")
        }

        fn visit_str<E>(self, v: &str) -> std::result::Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            Ok(vec![ResponsesInputItem::Message {
                role: "user".to_string(),
                content: ResponsesContent::Plain(v.to_string()),
            }])
        }

        fn visit_seq<A>(self, mut seq: A) -> std::result::Result<Self::Value, A::Error>
        where
            A: serde::de::SeqAccess<'de>,
        {
            let mut items = Vec::with_capacity(seq.size_hint().unwrap_or(0));
            while let Some(item) = seq.next_element::<ResponsesInputItem>()? {
                items.push(item);
            }
            Ok(items)
        }
    }

    deserializer.deserialize_any(InputVisitor)
}

/// A plain string or an array of parts, e.g.
/// `[{type:"input_text", text:"hi"}, {type:"input_image", ...}]`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ResponsesContent {
    Plain(String),
    Parts(Vec<Value>),
}

#[cfg(test)]
#[path = "../tests/unit/responses.rs"]
mod tests;
