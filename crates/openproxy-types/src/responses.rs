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
    Reasoning {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        content: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        summary: Option<Value>,
        #[serde(flatten)]
        extra: Map<String, Value>,
    },
    /// Item type this build does not know. Dropped with a debug log.
    Unknown,
}

fn value_as_string(v: &Value) -> String {
    v.as_str().map_or_else(|| v.to_string(), str::to_string)
}

fn parse_message_item(mut map: Map<String, Value>) -> ResponsesInputItem {
    let role = map
        .get("role")
        .and_then(Value::as_str)
        .unwrap_or("user")
        .to_string();
    let content = map
        .remove("content")
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_else(|| ResponsesContent::Plain(String::new()));
    ResponsesInputItem::Message { role, content }
}

fn parse_function_call_item(map: &Map<String, Value>) -> ResponsesInputItem {
    let call_id = map
        .get("call_id")
        .or_else(|| map.get("id"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let name = map
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let arguments = map
        .get("arguments")
        .map(value_as_string)
        .unwrap_or_default();
    ResponsesInputItem::FunctionCall {
        call_id,
        name,
        arguments,
    }
}

fn parse_function_call_output_item(map: &Map<String, Value>) -> ResponsesInputItem {
    let call_id = map
        .get("call_id")
        .or_else(|| map.get("id"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let output = map.get("output").map(value_as_string).unwrap_or_default();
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
    ResponsesInputItem::Reasoning {
        id,
        content,
        summary,
        extra: map,
    }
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
            Value::Object(map) => {
                let type_tag = map
                    .get("type")
                    .and_then(Value::as_str)
                    .map(str::to_lowercase);
                match type_tag.as_deref() {
                    Some("message") => parse_message_item(map),
                    Some("function_call") => parse_function_call_item(&map),
                    Some("function_call_output") => parse_function_call_output_item(&map),
                    Some("reasoning") => parse_reasoning_item(map),
                    Some(_) => ResponsesInputItem::Unknown,
                    None => {
                        if map.get("role").and_then(Value::as_str).is_some() {
                            parse_message_item(map)
                        } else if map.contains_key("call_id") && map.contains_key("output") {
                            parse_function_call_output_item(&map)
                        } else if (map.contains_key("call_id") || map.contains_key("id"))
                            && (map.contains_key("name") || map.contains_key("arguments"))
                        {
                            parse_function_call_item(&map)
                        } else if map.contains_key("encrypted_content")
                            || (map.contains_key("summary")
                                && (map.contains_key("content") || map.contains_key("id")))
                        {
                            parse_reasoning_item(map)
                        } else {
                            ResponsesInputItem::Unknown
                        }
                    }
                }
            }
            _ => ResponsesInputItem::Unknown,
        })
    }
}

impl ResponsesInputItem {
    pub fn reasoning_id(&self) -> Option<&str> {
        match self {
            ResponsesInputItem::Reasoning { id, .. } => id.as_deref(),
            _ => None,
        }
    }

    pub fn reasoning_encrypted_content(&self) -> Option<&str> {
        match self {
            ResponsesInputItem::Reasoning { extra, .. } => {
                extra.get("encrypted_content").and_then(Value::as_str)
            }
            _ => None,
        }
    }

    pub fn reasoning_summary(&self) -> Option<&Value> {
        match self {
            ResponsesInputItem::Reasoning { summary, .. } => summary.as_ref(),
            _ => None,
        }
    }

    pub fn reasoning_text(&self) -> Option<String> {
        match self {
            ResponsesInputItem::Reasoning {
                content,
                summary,
                extra,
                ..
            } => {
                if let Some(content) = content {
                    if let Some(s) = content.as_str()
                        && !s.is_empty()
                    {
                        return Some(s.to_string());
                    } else if let Some(arr) = content.as_array() {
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
                }
                if let Some(summary) = summary {
                    if let Some(s) = summary.as_str()
                        && !s.is_empty()
                    {
                        return Some(s.to_string());
                    } else if let Some(arr) = summary.as_array() {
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
                }
                if let Some(s) = extra.get("text").and_then(Value::as_str)
                    && !s.is_empty()
                {
                    return Some(s.to_string());
                }
                if let Some(s) = extra.get("reasoning_content").and_then(Value::as_str)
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
mod tests {
    use super::*;

    #[test]
    fn test_deepseek_harness_payload() {
        let raw = r#"{
            "model":"nerd",
            "input":[
                {
                    "role":"system",
                    "content":"Create a concise title for an AI coding-assistant session."
                },
                {
                    "role":"user",
                    "content":[{"type":"input_text","text":"Generate the session title"}]
                }
            ],
            "stream":true,
            "prompt_cache_key":"session-123",
            "store":false,
            "max_output_tokens":64
        }"#;

        let req: ResponsesRequest = serde_json::from_str(raw).expect("parse deepseek payload");
        assert_eq!(req.model, "nerd");
        assert_eq!(req.max_output_tokens, Some(64));
        assert!(req.stream);
        assert_eq!(req.input.len(), 2);

        match &req.input[0] {
            ResponsesInputItem::Message { role, content } => {
                assert_eq!(role, "system");
                match content {
                    ResponsesContent::Plain(text) => {
                        assert_eq!(
                            text,
                            "Create a concise title for an AI coding-assistant session."
                        );
                    }
                    _ => panic!("expected Plain content"),
                }
            }
            _ => panic!("expected Message item"),
        }

        match &req.input[1] {
            ResponsesInputItem::Message { role, content } => {
                assert_eq!(role, "user");
                match content {
                    ResponsesContent::Parts(parts) => {
                        assert_eq!(parts.len(), 1);
                        assert_eq!(parts[0]["type"], "input_text");
                        assert_eq!(parts[0]["text"], "Generate the session title");
                    }
                    _ => panic!("expected Parts content"),
                }
            }
            _ => panic!("expected Message item"),
        }
    }

    #[test]
    fn test_bare_string_input() {
        let raw = r#"{"model":"nerd","input":"tell me a joke"}"#;
        let req: ResponsesRequest = serde_json::from_str(raw).expect("parse bare string input");
        assert_eq!(req.input.len(), 1);
        match &req.input[0] {
            ResponsesInputItem::Message { role, content } => {
                assert_eq!(role, "user");
                match content {
                    ResponsesContent::Plain(t) => assert_eq!(t, "tell me a joke"),
                    _ => panic!("expected Plain"),
                }
            }
            _ => panic!("expected Message"),
        }
    }

    #[test]
    fn test_responses_input_reasoning() {
        let raw = r#"{
            "model": "gpt-5",
            "input": [
                {
                    "type": "reasoning",
                    "content": [
                        { "type": "reasoning_text", "text": "Analyzing the multi-turn prompt..." }
                    ],
                    "summary": []
                }
            ]
        }"#;
        let req: ResponsesRequest = serde_json::from_str(raw).expect("parse reasoning input");
        assert_eq!(req.input.len(), 1);
        match &req.input[0] {
            ResponsesInputItem::Reasoning { .. } => {
                assert_eq!(
                    req.input[0].reasoning_text().as_deref(),
                    Some("Analyzing the multi-turn prompt...")
                );
            }
            _ => panic!("expected Reasoning item"),
        }
    }

    #[test]
    fn test_responses_input_item_deserialize_all_variants_heuristics_and_unknown() {
        // 1) Plain string item -> Message { role: "user", content: Plain(_) }
        let s_item: ResponsesInputItem =
            serde_json::from_str(r#""hello plain""#).expect("plain string item");
        assert!(matches!(
            s_item,
            ResponsesInputItem::Message { ref role, content: ResponsesContent::Plain(ref t) }
                if role == "user" && t == "hello plain"
        ));

        // 2) Case-insensitive explicit `type` tags
        let msg_ci: ResponsesInputItem =
            serde_json::from_str(r#"{"type":"MESSAGE","role":"assistant","content":"hi"}"#)
                .expect("case-insensitive message");
        assert!(matches!(
            msg_ci,
            ResponsesInputItem::Message { ref role, content: ResponsesContent::Plain(ref t) }
                if role == "assistant" && t == "hi"
        ));

        let fc_ci: ResponsesInputItem = serde_json::from_str(
            r#"{"type":"FUNCTION_CALL","call_id":"c1","name":"search","arguments":"{\"q\":1}"}"#,
        )
        .expect("case-insensitive function_call");
        assert!(matches!(
            fc_ci,
            ResponsesInputItem::FunctionCall { ref call_id, ref name, ref arguments }
                if call_id == "c1" && name == "search" && arguments == r#"{"q":1}"#
        ));

        let fco_ci: ResponsesInputItem =
            serde_json::from_str(r#"{"type":"Function_Call_Output","call_id":"c1","output":"ok"}"#)
                .expect("case-insensitive function_call_output");
        assert!(matches!(
            fco_ci,
            ResponsesInputItem::FunctionCallOutput { ref call_id, ref output }
                if call_id == "c1" && output == "ok"
        ));

        // 3) Typeless heuristic branches (no `type` key)
        let role_only: ResponsesInputItem =
            serde_json::from_str(r#"{"role":"developer","content":"be brief"}"#)
                .expect("typeless role");
        assert!(matches!(
            role_only,
            ResponsesInputItem::Message { ref role, content: ResponsesContent::Plain(ref t) }
                if role == "developer" && t == "be brief"
        ));

        let typeless_fco: ResponsesInputItem =
            serde_json::from_str(r#"{"call_id":"c2","output":"done"}"#)
                .expect("typeless function_call_output");
        assert!(matches!(
            typeless_fco,
            ResponsesInputItem::FunctionCallOutput { ref call_id, ref output }
                if call_id == "c2" && output == "done"
        ));

        let typeless_fc: ResponsesInputItem =
            serde_json::from_str(r#"{"id":"c3","name":"calc","arguments":"{}"}"#)
                .expect("typeless function_call");
        assert!(matches!(
            typeless_fc,
            ResponsesInputItem::FunctionCall { ref call_id, ref name, .. }
                if call_id == "c3" && name == "calc"
        ));

        let typeless_enc: ResponsesInputItem =
            serde_json::from_str(r#"{"encrypted_content":"abc123"}"#)
                .expect("typeless encrypted_content reasoning");
        assert!(matches!(typeless_enc, ResponsesInputItem::Reasoning { .. }));

        let typeless_summary: ResponsesInputItem =
            serde_json::from_str(r#"{"id":"r1","summary":[{"text":"thought"}]}"#)
                .expect("typeless summary+id reasoning");
        assert!(matches!(
            typeless_summary,
            ResponsesInputItem::Reasoning { id: Some(ref id), .. } if id == "r1"
        ));

        // 4) Fallbacks to Unknown: unknown `type`, unrecognised object, JSON primitives
        let unk_type: ResponsesInputItem =
            serde_json::from_str(r#"{"type":"future_item","x":1}"#).expect("unknown type");
        assert!(matches!(unk_type, ResponsesInputItem::Unknown));

        let unk_obj: ResponsesInputItem =
            serde_json::from_str(r#"{"foo":"bar"}"#).expect("unknown object");
        assert!(matches!(unk_obj, ResponsesInputItem::Unknown));

        for prim in ["123", "true", "null", "[1,2]"] {
            let item: ResponsesInputItem = serde_json::from_str(prim).expect("primitive");
            assert!(
                matches!(item, ResponsesInputItem::Unknown),
                "expected Unknown for primitive {prim}"
            );
        }
    }
}
