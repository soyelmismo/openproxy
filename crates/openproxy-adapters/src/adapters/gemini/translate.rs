use super::media::parse_media_part_to_inline_data;
use super::types::{
    DEFAULT_GEMINI_MAX_OUTPUT_TOKENS, GeminiContent, GeminiFunctionCall,
    GeminiFunctionCallingConfig, GeminiFunctionCallingMode, GeminiFunctionDeclaration,
    GeminiFunctionResponse, GeminiGenerationConfig, GeminiPart, GeminiRequest, GeminiResponse,
    GeminiSafetySetting, GeminiThinkingConfig, GeminiTool, GeminiToolConfig, SENTINEL_SIGNATURE,
};
use openproxy_types::ResultExt;

fn map_single_content_part(part: &serde_json::Value) -> GeminiPart {
    if let Some(inline_data) = parse_media_part_to_inline_data(part) {
        return GeminiPart {
            inline_data: Some(inline_data),
            ..Default::default()
        };
    }
    GeminiPart {
        text: Some(openproxy_types::extract_content_part_text(part)),
        ..Default::default()
    }
}

fn message_content_to_gemini_parts(content: Option<&serde_json::Value>) -> Vec<GeminiPart> {
    match content {
        Some(serde_json::Value::Array(parts)) => {
            parts.iter().map(map_single_content_part).collect()
        }
        Some(serde_json::Value::Null) | None => vec![GeminiPart {
            text: Some(String::new()),
            ..Default::default()
        }],
        Some(value) => vec![map_single_content_part(value)],
    }
}

static DEFAULT_GEMINI_SAFETY_SETTINGS: [GeminiSafetySetting; 5] = [
    GeminiSafetySetting {
        category: std::borrow::Cow::Borrowed("HARM_CATEGORY_HARASSMENT"),
        threshold: std::borrow::Cow::Borrowed("BLOCK_NONE"),
    },
    GeminiSafetySetting {
        category: std::borrow::Cow::Borrowed("HARM_CATEGORY_HATE_SPEECH"),
        threshold: std::borrow::Cow::Borrowed("BLOCK_NONE"),
    },
    GeminiSafetySetting {
        category: std::borrow::Cow::Borrowed("HARM_CATEGORY_SEXUALLY_EXPLICIT"),
        threshold: std::borrow::Cow::Borrowed("BLOCK_NONE"),
    },
    GeminiSafetySetting {
        category: std::borrow::Cow::Borrowed("HARM_CATEGORY_DANGEROUS_CONTENT"),
        threshold: std::borrow::Cow::Borrowed("BLOCK_NONE"),
    },
    GeminiSafetySetting {
        category: std::borrow::Cow::Borrowed("HARM_CATEGORY_CIVIC_INTEGRITY"),
        threshold: std::borrow::Cow::Borrowed("BLOCK_NONE"),
    },
];

fn build_default_gemini_safety_settings() -> Vec<GeminiSafetySetting> {
    DEFAULT_GEMINI_SAFETY_SETTINGS.to_vec()
}

fn partition_messages_for_gemini(
    messages: &[openproxy_types::OpenAIMessage],
    target_model: Option<&str>,
) -> (Option<GeminiContent>, Vec<GeminiContent>) {
    let mut system_parts: Vec<std::borrow::Cow<'_, str>> = Vec::new();
    let mut contents: Vec<GeminiContent> = Vec::with_capacity(messages.len());
    let inject_signatures = target_model.is_some_and(gemini_model_supports_thinking);

    // Deterministic O(N) map of tool_call_id -> function_name without external state or cache
    let mut tool_id_to_name: std::collections::HashMap<&str, &str> =
        std::collections::HashMap::new();
    for m in messages {
        if let Some(tool_calls) = &m.tool_calls {
            for tc in tool_calls {
                if let Some(id) = tc.get("id").and_then(|v| v.as_str())
                    && let Some(name) = tc
                        .get("function")
                        .and_then(|f| f.get("name"))
                        .and_then(|n| n.as_str())
                {
                    tool_id_to_name.insert(id, name);
                }
            }
        }
    }

    for m in messages {
        match m.role.as_str() {
            "system" | "developer" => system_parts.push(m.extract_text_cow()),
            "user" => contents.push(GeminiContent {
                role: "user".to_string(),
                parts: message_content_to_gemini_parts(m.content.as_ref()),
            }),
            "assistant" => {
                let mut parts: Vec<GeminiPart> = match m.content.as_ref() {
                    Some(serde_json::Value::Array(arr)) => {
                        arr.iter().map(map_single_content_part).collect()
                    }
                    Some(serde_json::Value::String(s)) if !s.is_empty() => {
                        // If string contains <think>...</think>, split into thought part and text part
                        if let Some(start) = s.find("<think>")
                            && let Some(end) = s[start + 7..].find("</think>")
                        {
                            let thought_text = &s[start + 7..start + 7 + end];
                            let remainder = format!("{}{}", &s[..start], &s[start + 7 + end + 8..]);
                            let mut res = Vec::with_capacity(2);
                            if !thought_text.trim().is_empty() {
                                res.push(GeminiPart {
                                    text: Some(thought_text.trim().to_string()),
                                    thought: Some(true),
                                    ..Default::default()
                                });
                            }
                            if !remainder.trim().is_empty() {
                                res.push(GeminiPart {
                                    text: Some(remainder.trim().to_string()),
                                    ..Default::default()
                                });
                            }
                            res
                        } else {
                            vec![GeminiPart {
                                text: Some(s.clone()),
                                ..Default::default()
                            }]
                        }
                    }
                    Some(val) if !val.is_null() => vec![map_single_content_part(val)],
                    _ => Vec::new(),
                };

                // Check extra for reasoning_content / thinking if not already present
                if !parts.iter().any(|p| p.thought.unwrap_or(false))
                    && let Some(reasoning) = m
                        .extra
                        .get("reasoning_content")
                        .or_else(|| m.extra.get("thinking"))
                        .and_then(|v| v.as_str())
                    && !reasoning.trim().is_empty()
                {
                    parts.insert(
                        0,
                        GeminiPart {
                            text: Some(reasoning.trim().to_string()),
                            thought: Some(true),
                            ..Default::default()
                        },
                    );
                }

                if let Some(tool_calls) = &m.tool_calls {
                    for tc in tool_calls {
                        let name = tc
                            .get("function")
                            .and_then(|f| f.get("name"))
                            .and_then(|n| n.as_str())
                            .unwrap_or("")
                            .to_string();
                        let args: serde_json::Value = tc
                            .get("function")
                            .and_then(|f| f.get("arguments"))
                            .and_then(|a| {
                                if let Some(s) = a.as_str() {
                                    serde_json::from_str(s).ok()
                                } else {
                                    Some(a.clone())
                                }
                            })
                            .unwrap_or_else(|| serde_json::json!({}));
                        let id = tc.get("id").and_then(|id| id.as_str()).map(String::from);
                        let thought_signature = tc
                            .get("thoughtSignature")
                            .or_else(|| tc.get("thought_signature"))
                            .and_then(|s| s.as_str())
                            .filter(|s| crate::adapters::thought_signature_cache::is_real_thought_signature(s))
                            .map(String::from)
                            .or_else(|| {
                                id.as_deref().and_then(
                                    crate::adapters::thought_signature_cache::get_cached_thought_signature,
                                )
                            })
                            .or_else(|| {
                                if inject_signatures {
                                    Some(SENTINEL_SIGNATURE.to_string())
                                } else {
                                    None
                                }
                            });
                        parts.push(GeminiPart {
                            function_call: Some(GeminiFunctionCall { name, args, id }),
                            thought_signature,
                            ..Default::default()
                        });
                    }
                }
                if parts.is_empty() {
                    parts.push(GeminiPart {
                        text: Some(String::new()),
                        ..Default::default()
                    });
                }
                contents.push(GeminiContent {
                    role: "model".to_string(),
                    parts,
                });
            }
            "tool" => {
                let name = m
                    .name
                    .clone()
                    .or_else(|| {
                        m.tool_call_id
                            .as_deref()
                            .and_then(|id| tool_id_to_name.get(id).map(|s| (*s).to_string()))
                    })
                    .unwrap_or_else(|| {
                        m.tool_call_id
                            .clone()
                            .unwrap_or_else(|| "function".to_string())
                    });
                let response_val = match &m.content {
                    Some(serde_json::Value::Object(map)) => serde_json::Value::Object(map.clone()),
                    Some(serde_json::Value::Array(arr)) => serde_json::json!({ "output": arr }),
                    Some(serde_json::Value::String(s)) => {
                        if let Ok(val) = serde_json::from_str::<serde_json::Value>(s) {
                            if val.is_object() {
                                val
                            } else {
                                serde_json::json!({ "output": val })
                            }
                        } else {
                            serde_json::json!({ "output": s })
                        }
                    }
                    Some(serde_json::Value::Null) | None => serde_json::json!({ "output": "" }),
                    Some(other) => serde_json::json!({ "output": other }),
                };
                let function_part = GeminiPart {
                    function_response: Some(GeminiFunctionResponse {
                        name: name.clone(),
                        response: serde_json::json!({
                            "name": name,
                            "content": response_val,
                        }),
                        id: m.tool_call_id.clone(),
                    }),
                    ..Default::default()
                };

                if let Some(last) = contents.last_mut()
                    && last.role == "user"
                {
                    last.parts.push(function_part);
                } else {
                    contents.push(GeminiContent {
                        role: "user".to_string(),
                        parts: vec![function_part],
                    });
                }
            }
            _ => {}
        }
    }

    let system_instruction = match system_parts.as_slice() {
        [] => None,
        [single] => Some(GeminiContent {
            role: "system".to_string(),
            parts: vec![GeminiPart {
                text: Some(single.clone().into_owned()),
                ..Default::default()
            }],
        }),
        parts => Some(GeminiContent {
            role: "system".to_string(),
            parts: vec![GeminiPart {
                text: Some(parts.join("\n\n")),
                ..Default::default()
            }],
        }),
    };

    (system_instruction, contents)
}

/// Translate OpenAI-format `tools` + `tool_choice` into Gemini
/// `functionDeclarations` + `toolConfig`.
///
/// Returns `(None, None)` when there is nothing to send upstream,
/// preserving byte-identical output for the existing happy-path.
pub fn translate_openai_tools_to_gemini(
    tools: Option<&[serde_json::Value]>,
    tool_choice: Option<&serde_json::Value>,
) -> (Option<Vec<GeminiTool>>, Option<GeminiToolConfig>) {
    let Some(tools) = tools else {
        return (None, None);
    };
    if tools.is_empty() {
        return (None, None);
    }

    let declarations: Vec<GeminiFunctionDeclaration> = tools
        .iter()
        .filter_map(map_openai_tool_to_declaration)
        .collect();

    if declarations.is_empty() {
        return (None, None);
    }

    let tool_config = Some(tool_choice_to_config(tool_choice));

    (
        Some(vec![GeminiTool {
            function_declarations: declarations,
        }]),
        tool_config,
    )
}

fn map_openai_tool_to_declaration(tool: &serde_json::Value) -> Option<GeminiFunctionDeclaration> {
    let obj = tool.as_object()?;

    // Nested form (compat): {name, description, parameters}
    if let Some(name) = obj.get("name").and_then(|v| v.as_str()) {
        let parameters = match obj.get("parameters") {
            Some(p) if !p.is_object() => {
                tracing::warn!(
                    tool_name = name,
                    param_type = ?p,
                    "openai_to_gemini: tool `parameters` is not a JSON object; skipping tool to avoid Gemini 400"
                );
                return None;
            }
            Some(p) => {
                let mut p = p.clone();
                crate::schema_cleaner::clean_json_schema(&mut p);
                Some(p)
            }
            None => None,
        };
        return Some(GeminiFunctionDeclaration {
            name: name.to_string(),
            description: obj
                .get("description")
                .and_then(|v| v.as_str())
                .map(String::from),
            parameters,
        });
    }

    // Flat form: {type:"function", function:{name, description, parameters}}
    let func = obj.get("function")?.as_object()?;
    let name = func.get("name")?.as_str()?;
    let parameters = match func.get("parameters") {
        Some(p) if !p.is_object() => {
            tracing::warn!(
                tool_name = name,
                param_type = ?p,
                "openai_to_gemini: tool `parameters` is not a JSON object; skipping tool to avoid Gemini 400"
            );
            return None;
        }
        Some(p) => {
            let mut p = p.clone();
            crate::schema_cleaner::clean_json_schema(&mut p);
            Some(p)
        }
        None => None,
    };
    Some(GeminiFunctionDeclaration {
        name: name.to_string(),
        description: func
            .get("description")
            .and_then(|v| v.as_str())
            .map(String::from),
        parameters,
    })
}

fn tool_choice_to_config(tool_choice: Option<&serde_json::Value>) -> GeminiToolConfig {
    let Some(tc) = tool_choice else {
        return GeminiToolConfig {
            function_calling_config: GeminiFunctionCallingConfig {
                mode: GeminiFunctionCallingMode::Auto,
                allowed_function_names: None,
            },
        };
    };

    if let Some(s) = tc.as_str() {
        let mode = match s {
            "none" => GeminiFunctionCallingMode::None,
            "required" | "any" => GeminiFunctionCallingMode::Any,
            _ => GeminiFunctionCallingMode::Auto,
        };
        return GeminiToolConfig {
            function_calling_config: GeminiFunctionCallingConfig {
                mode,
                allowed_function_names: None,
            },
        };
    }

    if let Some(obj) = tc.as_object()
        && let Some(func) = obj.get("function").and_then(|v| v.as_object())
        && let Some(name) = func.get("name").and_then(|v| v.as_str())
    {
        return GeminiToolConfig {
            function_calling_config: GeminiFunctionCallingConfig {
                mode: GeminiFunctionCallingMode::Any,
                allowed_function_names: Some(vec![name.to_string()]),
            },
        };
    }

    GeminiToolConfig {
        function_calling_config: GeminiFunctionCallingConfig {
            mode: GeminiFunctionCallingMode::Auto,
            allowed_function_names: None,
        },
    }
}

/// Returns true if the Gemini model supports `thinkingConfig` (thinking budget).
///
/// Gemma models (e.g. `gemma-4-26b-a4b-it`, `gemma-2-27b-it`), legacy Gemini 1.x models,
/// and distilled/lite models do not support thinking tokens and strictly reject `thinkingBudget`
/// with HTTP 400 INVALID_ARGUMENT ("Thinking budget is not supported for this model.").
pub fn gemini_model_supports_thinking(model: &str) -> bool {
    let lower = model.to_ascii_lowercase();
    let m = lower.strip_prefix("models/").unwrap_or(&lower);
    let m = m.split('/').next_back().unwrap_or(m);

    if m.is_empty() || m.contains("gemma") {
        return false;
    }
    if m.starts_with("gemini-1.") || m == "gemini-pro" || m.starts_with("gemini-pro-") {
        return false;
    }
    if m.contains("lite") {
        return false;
    }
    if m.contains("embedding") || m.contains("learnlm") || m.contains("imagen") || m.contains("aqa")
    {
        return false;
    }
    m.contains("thinking")
        || m.contains("gemini-2.")
        || m.contains("gemini-3.")
        || m.contains("gemini-4")
        || m.contains("gemini-exp")
}

/// Normalizes and ensures `thoughtSignature` is present for function calls in Gemini thinking models.
pub fn inject_gemini_thought_signatures(contents: &mut [serde_json::Value]) {
    for msg in contents.iter_mut() {
        let role = msg.get("role").and_then(|r| r.as_str()).unwrap_or("");
        let is_model = role == "model" || role == "assistant";

        let Some(parts) = msg.get_mut("parts").and_then(|p| p.as_array_mut()) else {
            continue;
        };

        // Normalize snake_case thought_signature to camelCase thoughtSignature
        for part in parts.iter_mut() {
            if let Some(obj) = part.as_object_mut()
                && let Some(sig) = obj.remove("thought_signature")
                && !obj.contains_key("thoughtSignature")
            {
                obj.insert("thoughtSignature".to_string(), sig);
            }
        }

        if !is_model {
            continue;
        }

        for part in parts.iter_mut() {
            let has_fc = part.get("functionCall").is_some() || part.get("function_call").is_some();
            if has_fc {
                let has_real_sig = part
                    .get("thoughtSignature")
                    .and_then(|s| s.as_str())
                    .is_some_and(
                        crate::adapters::thought_signature_cache::is_real_thought_signature,
                    );
                if !has_real_sig {
                    let fc_id = part
                        .get("functionCall")
                        .or_else(|| part.get("function_call"))
                        .and_then(|fc| fc.get("id"))
                        .and_then(|id| id.as_str());
                    if let Some(cached) = fc_id.and_then(
                        crate::adapters::thought_signature_cache::get_cached_thought_signature,
                    ) {
                        part["thoughtSignature"] = serde_json::json!(cached);
                    } else if part
                        .get("thoughtSignature")
                        .and_then(|s| s.as_str())
                        .is_none_or(|s| s.trim().is_empty())
                    {
                        part["thoughtSignature"] = serde_json::json!(SENTINEL_SIGNATURE);
                    }
                }
            }
        }
    }
}

/// Convert an OpenAI-format chat completion request to Gemini format.
pub fn openai_to_gemini(
    req: &openproxy_types::OpenAIRequest,
    override_messages: &[openproxy_types::OpenAIMessage],
) -> GeminiRequest {
    openai_to_gemini_with_model(req, override_messages, None)
}

/// Convert an OpenAI-format chat completion request to Gemini format with explicit target model awareness.
pub fn translate_response_format_to_gemini(
    req: &openproxy_types::OpenAIRequest,
) -> (Option<String>, Option<serde_json::Value>) {
    let fmt = req
        .extra
        .get("response_format")
        .or_else(|| req.extra.get("text").and_then(|t| t.get("format")));

    let Some(fmt) = fmt else {
        return (None, None);
    };

    let Some(fmt_type) = fmt.get("type").and_then(|v| v.as_str()) else {
        return (None, None);
    };

    match fmt_type {
        "json_object" => (Some("application/json".to_string()), None),
        "json_schema" => {
            let schema_opt = fmt
                .get("json_schema")
                .and_then(|j| j.get("schema"))
                .or_else(|| fmt.get("schema"));

            if let Some(raw_schema) = schema_opt {
                let mut schema = raw_schema.clone();
                crate::schema_cleaner::clean_json_schema(&mut schema);
                (Some("application/json".to_string()), Some(schema))
            } else {
                (Some("application/json".to_string()), None)
            }
        }
        _ => (None, None),
    }
}

pub fn openai_to_gemini_with_model(
    req: &openproxy_types::OpenAIRequest,
    override_messages: &[openproxy_types::OpenAIMessage],
    target_model: Option<&str>,
) -> GeminiRequest {
    let effective_model = target_model
        .filter(|m| !m.is_empty())
        .unwrap_or(req.model.as_str());

    let (system_instruction, contents) =
        partition_messages_for_gemini(override_messages, Some(effective_model));

    let thinking_config = if gemini_model_supports_thinking(effective_model) {
        req.extra
            .get("reasoning_effort")
            .and_then(|v| v.as_str())
            .or_else(|| req.extra.get("thinking_effort").and_then(|v| v.as_str()))
            .map(|effort| {
                let budget = match effort {
                    "none" => 0,
                    "low" => 1024,
                    "medium" => 8192,
                    "high" => 16384,
                    "max" | "xhigh" => 32768,
                    s => s.parse::<i32>().unwrap_or(8192),
                };
                GeminiThinkingConfig {
                    thinking_budget: budget,
                    include_thoughts: (budget > 0).then_some(true),
                }
            })
    } else {
        None
    };

    let max_output_tokens = req
        .max_tokens
        .or_else(|| {
            req.extra
                .get("max_completion_tokens")
                .and_then(|v| v.as_u64())
                .map(|v| v as u32)
        })
        .or(Some(DEFAULT_GEMINI_MAX_OUTPUT_TOKENS));

    let (response_mime_type, response_schema) = translate_response_format_to_gemini(req);

    let generation_config = GeminiGenerationConfig {
        temperature: req.temperature,
        top_p: req.top_p,
        max_output_tokens,
        stop_sequences: req.stop.clone(),
        thinking_config,
        response_mime_type,
        response_schema,
        response_json_schema: None,
    };

    let (tools, tool_config) =
        translate_openai_tools_to_gemini(req.tools.as_deref(), req.tool_choice.as_ref());

    let session_id = req
        .extra
        .get("session_id")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    GeminiRequest {
        contents,
        system_instruction,
        generation_config: Some(generation_config),
        safety_settings: Some(build_default_gemini_safety_settings()),
        tools,
        tool_config,
        session_id,
    }
}

crate::define_jump_map! {
    /// O(1) jump-map for translating Gemini finish reasons to OpenAI finish reasons.
    pub fn map_gemini_finish_reason(reason: &str) -> &'static str {
        "MAX_TOKENS" => "length",
        "SAFETY" | "RECITATION" | "BLOCKLIST" => "content_filter",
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

/// Serialize an OpenAI chat request into Gemini wire-format bytes.
pub fn serialize_gemini_request(
    req: &openproxy_types::OpenAIRequest,
    messages: &[openproxy_types::OpenAIMessage],
) -> std::result::Result<bytes::Bytes, openproxy_types::error::CoreError> {
    serialize_gemini_request_with_model(req, messages, Some(req.model.as_str()))
}

/// Serialize an OpenAI chat request into Gemini wire-format bytes with model awareness.
pub fn serialize_gemini_request_with_model(
    req: &openproxy_types::OpenAIRequest,
    messages: &[openproxy_types::OpenAIMessage],
    target_model: Option<&str>,
) -> std::result::Result<bytes::Bytes, openproxy_types::error::CoreError> {
    let gemini_req = openai_to_gemini_with_model(req, messages, target_model);
    serde_json::to_vec(&gemini_req)
        .map(bytes::Bytes::from)
        .ctx_parse("serialize gemini request")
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_default_gemini_safety_settings_borrowed_cow() {
        let settings = build_default_gemini_safety_settings();
        assert_eq!(settings.len(), 5);
        for s in &settings {
            assert!(matches!(s.category, std::borrow::Cow::Borrowed(_)));
            assert!(matches!(
                s.threshold,
                std::borrow::Cow::Borrowed("BLOCK_NONE")
            ));
        }
    }
}
