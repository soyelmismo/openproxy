use crate::error::ApiError;
use axum::response::IntoResponse;

const MAX_TOOL_CALLS: usize = 64;
const MAX_ID_LEN: usize = 128;

pub(crate) fn sanitize_tool_calls(messages: &mut Vec<openproxy_types::OpenAIMessage>) {
    disambiguate_duplicate_tool_call_ids(messages);

    let mut last_assistant_tool_calls: Vec<String> = Vec::new();

    messages.retain_mut(|msg| match msg.role.as_str() {
        "assistant" => {
            last_assistant_tool_calls = extract_assistant_tool_call_ids(msg);
            true
        }
        "tool" => {
            let Some(pos) = find_matching_tool_call(msg, &last_assistant_tool_calls) else {
                return false;
            };
            last_assistant_tool_calls.remove(pos);
            true
        }
        _ => {
            last_assistant_tool_calls.clear();
            true
        }
    });

    prune_unfulfilled_tool_calls(messages);
}

/// Disambiguates duplicate `id`s within each assistant message's `tool_calls`
/// and updates the immediately following corresponding `tool` messages to match.
///
/// If an assistant message contains multiple tool calls with the same `id` (e.g.
/// three calls all with `id: "call_0"`), OpenAI-compatible providers like StepFun
/// reject the request with HTTP 400 `input_invalid`. This renames duplicate IDs
/// sequentially (`call_0`, `call_0_1`, `call_0_2`) and updates the trailing `tool`
/// responses in 1-to-1 matching order.
fn disambiguate_duplicate_tool_call_ids(messages: &mut [openproxy_types::OpenAIMessage]) {
    let mut i = 0;
    while i < messages.len() {
        if messages[i].role == "assistant"
            && let Some(calls) = &mut messages[i].tool_calls
            && !calls.is_empty()
        {
            let mut seen_ids = std::collections::HashMap::<String, usize>::new();
            let mut replacements = std::collections::HashMap::<String, Vec<String>>::new();

            for call in calls.iter_mut() {
                if let Some(obj) = call.as_object_mut()
                    && let Some(id_val) = obj.get_mut("id")
                    && let Some(id_str) = id_val.as_str()
                {
                    let count = seen_ids.entry(id_str.to_string()).or_insert(0);
                    if *count > 0 {
                        let new_id = format!("{id_str}_{count}");
                        replacements
                            .entry(id_str.to_string())
                            .or_default()
                            .push(new_id.clone());
                        *id_val = serde_json::Value::String(new_id);
                    }
                    *count += 1;
                }
            }

            // Update matching subsequent tool messages before the next non-tool turn
            if !replacements.is_empty() {
                let mut tool_idx = i + 1;
                let mut replacement_cursors = std::collections::HashMap::<String, usize>::new();

                while tool_idx < messages.len() && messages[tool_idx].role == "tool" {
                    if let Some(t_id) = messages[tool_idx].tool_call_id.as_deref()
                        && let Some(new_ids) = replacements.get(t_id)
                    {
                        let cursor = replacement_cursors.entry(t_id.to_string()).or_insert(0);
                        if *cursor > 0 && (*cursor - 1) < new_ids.len() {
                            messages[tool_idx].tool_call_id = Some(new_ids[*cursor - 1].clone());
                        }
                        *cursor += 1;
                    }
                    tool_idx += 1;
                }
            }
        }
        i += 1;
    }
}

fn extract_assistant_tool_call_ids(msg: &mut openproxy_types::OpenAIMessage) -> Vec<String> {
    let Some(calls) = &mut msg.tool_calls else {
        return Vec::new();
    };
    calls.truncate(MAX_TOOL_CALLS);
    calls
        .iter()
        .filter_map(|call| call.get("id").and_then(|v| v.as_str()))
        .filter(|id| id.len() <= MAX_ID_LEN)
        .map(ToString::to_string)
        .collect()
}

fn find_matching_tool_call(
    msg: &openproxy_types::OpenAIMessage,
    last_assistant_tool_calls: &[String],
) -> Option<usize> {
    let id = msg.tool_call_id.as_deref()?;
    if id.len() > MAX_ID_LEN {
        return None;
    }
    last_assistant_tool_calls.iter().position(|c| c == id)
}

fn prune_unfulfilled_tool_calls(messages: &mut [openproxy_types::OpenAIMessage]) {
    let mut remainder = messages;
    while let Some((msg, tail)) = remainder.split_first_mut() {
        remainder = tail;
        if msg.role == "assistant"
            && let Some(calls) = &mut msg.tool_calls
        {
            calls.retain(|call| is_tool_call_fulfilled(call, remainder));
            if calls.is_empty() {
                msg.tool_calls = None;
            }
        }
    }
}

fn is_tool_call_fulfilled(
    call: &serde_json::Value,
    following_messages: &[openproxy_types::OpenAIMessage],
) -> bool {
    let Some(id) = call.get("id").and_then(|v| v.as_str()) else {
        return false;
    };
    id.len() <= MAX_ID_LEN
        && following_messages
            .iter()
            .take_while(|m| m.role == "tool")
            .take(MAX_TOOL_CALLS)
            .any(|m| m.tool_call_id.as_deref() == Some(id))
}

pub(crate) fn inject_deepseek_reasoning_if_needed(parsed: &mut openproxy_types::OpenAIRequest) {
    if parsed
        .model
        .as_bytes()
        .windows(8)
        .any(|w| w.eq_ignore_ascii_case(b"deepseek"))
    {
        for msg in &mut parsed.messages {
            if msg.role == "assistant" && !msg.extra.contains_key("reasoning_content") {
                msg.extra.insert(
                    "reasoning_content".to_string(),
                    serde_json::Value::String(String::new()),
                );
            }
        }
    }
}

pub(crate) fn normalize_responses_content_parts(
    parts: &[serde_json::Value],
) -> Option<serde_json::Value> {
    if parts.is_empty() {
        return None;
    }
    let all_text = parts.iter().all(|p| {
        let t = p.get("type").and_then(|v| v.as_str()).unwrap_or("text");
        matches!(t, "text" | "input_text" | "output_text")
    });
    if all_text {
        let mut combined = String::new();
        for p in parts {
            if let Some(t) = p.get("text").and_then(|s| s.as_str()) {
                combined.push_str(t);
            }
        }
        return Some(serde_json::Value::String(combined));
    }
    let normalized: Vec<serde_json::Value> = parts
        .iter()
        .map(|p| {
            if let serde_json::Value::Object(mut map) = p.clone() {
                map.remove("annotations");
                if let Some(t) = map.get("type").and_then(|v| v.as_str()) {
                    if t == "input_text" || t == "output_text" {
                        map.insert(
                            "type".to_string(),
                            serde_json::Value::String("text".to_string()),
                        );
                    } else if t == "input_image" {
                        map.insert(
                            "type".to_string(),
                            serde_json::Value::String("image_url".to_string()),
                        );
                    }
                }
                serde_json::Value::Object(map)
            } else {
                p.clone()
            }
        })
        .collect();
    Some(serde_json::Value::Array(normalized))
}

pub(crate) fn normalize_responses_tools(
    tools: Option<Vec<serde_json::Value>>,
) -> Option<Vec<serde_json::Value>> {
    let tools = tools?;
    let normalized: Vec<serde_json::Value> = tools
        .into_iter()
        .map(|tool| {
            if let serde_json::Value::Object(mut map) = tool {
                if map.contains_key("function") {
                    return serde_json::Value::Object(map);
                }
                let is_function = map
                    .get("type")
                    .and_then(|v| v.as_str())
                    .is_none_or(|t| t == "function");
                if is_function
                    && (map.contains_key("name")
                        || map.contains_key("parameters")
                        || map.contains_key("description"))
                {
                    let mut fn_obj = serde_json::Map::new();
                    if let Some(name) = map.remove("name") {
                        fn_obj.insert("name".to_string(), name);
                    }
                    if let Some(desc) = map.remove("description") {
                        fn_obj.insert("description".to_string(), desc);
                    }
                    if let Some(params) = map.remove("parameters") {
                        fn_obj.insert("parameters".to_string(), params);
                    }
                    if let Some(strict) = map.remove("strict") {
                        fn_obj.insert("strict".to_string(), strict);
                    }
                    map.insert(
                        "type".to_string(),
                        serde_json::Value::String("function".to_string()),
                    );
                    map.insert("function".to_string(), serde_json::Value::Object(fn_obj));
                }
                serde_json::Value::Object(map)
            } else {
                tool
            }
        })
        .collect();
    Some(normalized)
}

/// Translate a Responses-protocol request body into the internal
/// OpenAIRequest shape the pipeline consumes. Mirrors the logic in
/// `handlers::responses::translate_responses_to_openai` but is
/// invoked from `auth_middleware` so the routing layer can resolve
/// the combo using the synthetic OpenAI payload.
fn translate_responses_text_format_to_openai(
    fmt: serde_json::Value,
) -> Option<serde_json::Value> {
    let obj = fmt.as_object()?;
    let kind = obj.get("type").and_then(serde_json::Value::as_str)?;
    if kind != "json_schema" {
        return Some(fmt);
    }

    let source = obj
        .get("json_schema")
        .and_then(serde_json::Value::as_object)
        .unwrap_or(obj);

    let mut js = serde_json::Map::new();
    for key in ["name", "description", "schema", "strict"] {
        if let Some(val) = source.get(key) {
            js.insert(key.to_string(), val.clone());
        }
    }
    Some(serde_json::json!({
        "type": "json_schema",
        "json_schema": serde_json::Value::Object(js),
    }))
}

pub(crate) fn translate_responses_to_openai(
    req: &openproxy_types::ResponsesRequest,
) -> openproxy_types::OpenAIRequest {
    use openproxy_types::{OpenAIMessage, ResponsesInputItem};

    let mut messages: Vec<OpenAIMessage> = Vec::with_capacity(req.input.len() + 1);

    let already_has_instructions = req.input.first().is_some_and(|item| match item {
        ResponsesInputItem::Message { role, content }
            if role == "system" || role == "developer" =>
        {
            req.instructions
                .as_deref()
                .is_some_and(|inst| match content {
                    openproxy_types::ResponsesContent::Plain(s) => s.trim() == inst.trim(),
                    openproxy_types::ResponsesContent::Parts(parts) => parts
                        .first()
                        .and_then(|p| p.get("text"))
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|t| t.trim() == inst.trim()),
                })
        }
        _ => false,
    });

    if !already_has_instructions
        && let Some(instructions) = req.instructions.as_deref().filter(|s| !s.is_empty())
    {
        messages.push(OpenAIMessage {
            role: "system".to_string(),
            content: Some(serde_json::Value::String(instructions.to_string())),
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extra: serde_json::Map::new(),
        });
    }

    #[derive(Default)]
    struct PendingReasoningState {
        text: Option<String>,
        id: Option<String>,
        encrypted_content: Option<String>,
        summary: Option<serde_json::Value>,
    }

    impl PendingReasoningState {
        fn is_empty(&self) -> bool {
            self.text.as_ref().is_none_or(String::is_empty)
                && self.id.as_ref().is_none_or(String::is_empty)
                && self.encrypted_content.as_ref().is_none_or(String::is_empty)
                && self
                    .summary
                    .as_ref()
                    .is_none_or(|v| v.is_null() || v.as_array().is_some_and(Vec::is_empty))
        }

        fn apply_to_extra(&self, extra: &mut serde_json::Map<String, serde_json::Value>) {
            if let Some(r) = &self.text {
                extra.insert(
                    "reasoning_content".to_string(),
                    serde_json::Value::String(r.clone()),
                );
            }
            if let Some(id) = &self.id {
                extra.insert(
                    "reasoning_id".to_string(),
                    serde_json::Value::String(id.clone()),
                );
            }
            if let Some(enc) = &self.encrypted_content {
                extra.insert(
                    "reasoning_encrypted_content".to_string(),
                    serde_json::Value::String(enc.clone()),
                );
            }
            if let Some(sum) = &self.summary {
                extra.insert("reasoning_summary".to_string(), sum.clone());
            }
        }
    }

    let mut pending_reasoning: Option<PendingReasoningState> = None;
    let flush_reasoning = |msgs: &mut Vec<OpenAIMessage>, r: PendingReasoningState| {
        if r.is_empty() {
            return;
        }
        if let Some(last_msg) = msgs.last_mut().filter(|m| {
            m.role == "assistant"
                && !m.extra.contains_key("reasoning_content")
                && !m.extra.contains_key("reasoning_encrypted_content")
        }) {
            r.apply_to_extra(&mut last_msg.extra);
            return;
        }
        let mut synth_extra = serde_json::Map::new();
        r.apply_to_extra(&mut synth_extra);
        msgs.push(OpenAIMessage {
            role: "assistant".to_string(),
            content: Some(serde_json::Value::String(String::new())),
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extra: synth_extra,
        });
    };

    for item in &req.input {
        match item {
            ResponsesInputItem::Reasoning { .. } => {
                let r_text = item.reasoning_text();
                let r_id = item.reasoning_id().map(str::to_string);
                let r_enc = item.reasoning_encrypted_content().map(str::to_string);
                let r_sum = item.reasoning_summary().cloned();

                let has_data = r_text.as_ref().is_some_and(|s| !s.is_empty())
                    || r_id.as_ref().is_some_and(|s| !s.is_empty())
                    || r_enc.as_ref().is_some_and(|s| !s.is_empty())
                    || r_sum
                        .as_ref()
                        .is_some_and(|v| !v.is_null() && !v.as_array().is_some_and(Vec::is_empty));

                if has_data {
                    let state =
                        pending_reasoning.get_or_insert_with(PendingReasoningState::default);
                    if let Some(txt) = r_text {
                        if let Some(prev) = state.text.as_mut() {
                            if !prev.is_empty() && !txt.is_empty() {
                                prev.push('\n');
                            }
                            prev.push_str(&txt);
                        } else {
                            state.text = Some(txt);
                        }
                    }
                    if let Some(id) = r_id {
                        state.id = Some(id);
                    }
                    if let Some(enc) = r_enc {
                        state.encrypted_content = Some(enc);
                    }
                    if let Some(sum) = r_sum {
                        state.summary = Some(sum);
                    }
                }
            }
            ResponsesInputItem::Message { role, content } => {
                let content_value = match content {
                    openproxy_types::ResponsesContent::Plain(s) => {
                        Some(serde_json::Value::String(s.clone()))
                    }
                    openproxy_types::ResponsesContent::Parts(parts) => {
                        normalize_responses_content_parts(parts)
                    }
                };
                let mut extra = serde_json::Map::new();
                if role == "assistant" {
                    if let Some(r) = pending_reasoning.take() {
                        r.apply_to_extra(&mut extra);
                    }
                } else if let Some(r) = pending_reasoning.take() {
                    flush_reasoning(&mut messages, r);
                }
                messages.push(OpenAIMessage {
                    role: role.clone(),
                    content: content_value,
                    name: None,
                    tool_call_id: None,
                    tool_calls: None,
                    extra,
                });
            }
            ResponsesInputItem::FunctionCall {
                call_id,
                name,
                arguments,
            } => {
                let tool_call = serde_json::json!({
                    "id": call_id,
                    "type": "function",
                    "function": { "name": name, "arguments": arguments }
                });
                let mut extra = serde_json::Map::new();
                if let Some(r) = pending_reasoning.take() {
                    r.apply_to_extra(&mut extra);
                }
                messages.push(OpenAIMessage {
                    role: "assistant".to_string(),
                    content: None,
                    name: None,
                    tool_call_id: None,
                    tool_calls: Some(vec![tool_call]),
                    extra,
                });
            }
            ResponsesInputItem::FunctionCallOutput { call_id, output } => {
                if let Some(r) = pending_reasoning.take() {
                    flush_reasoning(&mut messages, r);
                }
                messages.push(OpenAIMessage {
                    role: "tool".to_string(),
                    content: Some(serde_json::Value::String(output.clone())),
                    name: None,
                    tool_call_id: Some(call_id.clone()),
                    tool_calls: None,
                    extra: serde_json::Map::new(),
                });
            }
            ResponsesInputItem::Unknown => {
                tracing::debug!("POST /v1/responses auth_middleware: unknown input item dropped");
            }
        }
    }

    if let Some(r) = pending_reasoning.take() {
        flush_reasoning(&mut messages, r);
    }

    let max_tokens = req.max_output_tokens.or_else(|| {
        req.extra
            .get("max_tokens")
            .and_then(|v| v.as_u64())
            .map(|v| v as u32)
    });

    let mut extra = req.extra.clone();
    extra.remove("input");
    extra.remove("max_output_tokens");
    if let Some(reasoning) = extra.remove("reasoning") {
        if let Some(effort) = reasoning.get("effort").and_then(serde_json::Value::as_str)
            && !extra.contains_key("reasoning_effort")
        {
            extra.insert(
                "reasoning_effort".to_string(),
                serde_json::Value::String(effort.to_string()),
            );
        }
        if let Some(summary) = reasoning.get("summary")
            && !summary.is_null()
            && !extra.contains_key("reasoning_summary")
        {
            extra.insert("reasoning_summary".to_string(), summary.clone());
        }
    }
    if let Some(instructions) = req.instructions.as_deref()
        && !instructions.is_empty()
    {
        extra.insert(
            "instructions".to_string(),
            serde_json::Value::String(instructions.to_string()),
        );
    }
    if let Some(mut text_val) = extra.remove("text") {
        if let Some(text_obj) = text_val.as_object_mut() {
            if let Some(fmt) = text_obj.remove("format")
                && !extra.contains_key("response_format")
                && let Some(rf) = translate_responses_text_format_to_openai(fmt)
            {
                extra.insert("response_format".to_string(), rf);
            }
            if !text_obj.is_empty() {
                extra.insert("text".to_string(), text_val);
            }
        } else {
            extra.insert("text".to_string(), text_val);
        }
    }

    openproxy_types::OpenAIRequest {
        model: req.model.clone(),
        messages,
        tools: normalize_responses_tools(req.tools.clone()),
        tool_choice: req.tool_choice.clone(),
        user: None,
        extra,
        temperature: req.temperature,
        max_tokens,
        top_p: req.top_p,
        top_k: None,
        stream: req.stream,
        stop: None,
    }
}

pub(crate) async fn read_request_body_capped(
    body: axum::body::Body,
    limit: usize,
) -> Result<bytes::Bytes, Box<axum::response::Response>> {
    match axum::body::to_bytes(body, limit).await {
        Ok(b) => Ok(b),
        Err(e) => {
            let err_str = e.to_string();
            if err_str.contains("length limit exceeded") {
                Err(Box::new(axum::response::IntoResponse::into_response(
                    axum::http::StatusCode::PAYLOAD_TOO_LARGE,
                )))
            } else {
                // Body read failure (transport, not the client's JSON): answer a
                // plain 400 without echoing internal reader details (audit F2).
                Err(Box::new(
                    ApiError(openproxy_types::CoreError::Validation(
                        "failed to read request body".into(),
                    ))
                    .into_response(),
                ))
            }
        }
    }
}

/// Redact the PII "sidecar" fields of a chat request at intake.
///
/// Security (audit H-9): the PII engine only redacts `messages`
/// (`Preamble to every formatter`). The OpenAI `user` field and the
/// Anthropic `metadata.user_id` (which the lenient parse flattens into
/// `extra`) are the standard end-user identifiers the SDKs attach, and they
/// were serialized verbatim to the upstream provider — defeating the
/// documented "Zero-Leak PII" guarantee whenever a client put personal data
/// outside `messages`.
///
/// Redaction happens here, BEFORE the request is wrapped in its shared `Arc`
/// and BEFORE `ParsedChatRequest.bytes` is frozen, so every downstream
/// consumer (formatters, Anthropic/Gemini translations, in-handler re-parses
/// of `/v1/messages`, and the usage-recording raw-bytes fallback) observes
/// the redacted value. A separate `PiiSession` is used: the `user` field is
/// never echoed back in responses, so its placeholders need no restoration
/// mapping.
///
/// Returns `true` when any value changed, so the caller can re-serialize the
/// raw body bytes to keep them consistent with the redacted parse.
pub(crate) fn redact_pii_sidecar_fields(
    parsed: &mut openproxy_types::OpenAIRequest,
    pii_config: &openproxy_types::config::PiiConfig,
) -> bool {
    if !pii_config.pii_enabled {
        return false;
    }
    let engine = openproxy_pipeline::PiiEngine::from_config(pii_config);
    let mut session = openproxy_pipeline::PiiSession::new(pii_config.pii_reversible);
    let mut changed = false;

    if let Some(user) = parsed.user.as_mut() {
        let redacted = engine.redact_text(user, &mut session);
        if redacted != *user {
            *user = redacted;
            changed = true;
        }
    }

    // Anthropic-native `metadata.user_id` flattened into `extra` by the
    // lenient parse; kept in sync with the `user` field semantics.
    if let Some(serde_json::Value::Object(metadata)) = parsed.extra.get_mut("metadata")
        && let Some(serde_json::Value::String(user_id)) = metadata.get_mut("user_id")
    {
        let redacted = engine.redact_text(user_id, &mut session);
        if redacted != *user_id {
            *user_id = redacted;
            changed = true;
        }
    }

    changed
}

#[cfg(test)]
mod pii_sidecar_tests {
    use super::*;

    fn pii_config() -> openproxy_types::config::PiiConfig {
        serde_json::from_value(serde_json::json!({
            "pii_enabled": true,
            "pii_entities": ["email"]
        }))
        .expect("pii config")
    }

    fn parse_request(json: serde_json::Value) -> openproxy_types::OpenAIRequest {
        serde_json::from_value(json).expect("parse request")
    }

    /// Audit H-9 reproduction: the `user` field and `metadata.user_id` carry
    /// the same PII as `messages`, but only `messages` were redacted — the
    /// identifiers reached the upstream provider in clear text.
    #[test]
    fn user_and_metadata_user_id_are_redacted_when_pii_enabled() {
        let mut req = parse_request(serde_json::json!({
            "model": "m",
            "messages": [{"role": "user", "content": "contact alice@corp.com"}],
            "user": "alice@corp.com",
            "metadata": {"user_id": "bob@corp.com"}
        }));
        let changed = redact_pii_sidecar_fields(&mut req, &pii_config());
        assert!(changed, "at least one sidecar field must change");
        let user = req.user.as_deref().expect("user kept");
        assert!(!user.contains("alice@corp.com"), "user redacted: {user}");
        let metadata = req.extra.get("metadata").expect("metadata kept");
        let uid = metadata
            .get("user_id")
            .and_then(|v| v.as_str())
            .expect("user_id kept");
        assert!(!uid.contains("bob@corp.com"), "user_id redacted: {uid}");
    }

    #[test]
    fn sidecar_fields_untouched_when_pii_disabled_or_clean() {
        let mut req = parse_request(serde_json::json!({
            "model": "m",
            "messages": [],
            "user": "anonymous-session-42"
        }));
        assert!(!redact_pii_sidecar_fields(&mut req, &pii_config()));
        assert_eq!(req.user.as_deref(), Some("anonymous-session-42"));
    }
}
