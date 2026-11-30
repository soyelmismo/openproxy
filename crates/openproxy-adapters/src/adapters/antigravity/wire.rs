//! Wire payload sanitization, key normalization, and session ID helpers for Antigravity.

pub(crate) fn sanitize_antigravity_contents(
    contents: &mut serde_json::Value,
    physical_model: &str,
) {
    let Some(arr) = contents.as_array_mut() else {
        return;
    };
    let is_claude = physical_model.to_ascii_lowercase().contains("claude");
    let target_role = if is_claude { "user" } else { "model" };
    let mut last_call_ids: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();

    for msg in arr.iter_mut() {
        let has_fr = msg
            .get("parts")
            .and_then(|p| p.as_array())
            .is_some_and(|parts| parts.iter().any(|p| p.get("functionResponse").is_some()));
        if has_fr || msg.get("role").and_then(|r| r.as_str()) == Some("function") {
            msg["role"] = serde_json::json!(target_role);
        }

        let Some(parts) = msg.get_mut("parts").and_then(|p| p.as_array_mut()) else {
            continue;
        };

        if is_claude {
            // Cloud Code drops empty protobuf strings, leaving Claude text blocks
            // without the required text field. Keep tool/media parts and turn order.
            parts.retain(|part| part.get("text").and_then(|text| text.as_str()) != Some(""));
            if parts.is_empty() {
                parts.push(serde_json::json!({ "text": "..." }));
            }
        }

        for part in parts.iter_mut() {
            if let Some(fc) = part.get_mut("functionCall").and_then(|f| f.as_object_mut()) {
                let name = fc
                    .get("name")
                    .and_then(|n| n.as_str())
                    .unwrap_or("")
                    .to_string();
                let raw_id = fc.get("id").and_then(|i| i.as_str()).unwrap_or("");
                let norm_id = if raw_id.is_empty() {
                    format!("call_{}", uuid::Uuid::new_v4().simple())
                } else if !raw_id.starts_with("call_") {
                    format!("call_{raw_id}")
                } else {
                    raw_id.to_string()
                };
                fc.insert("id".to_string(), serde_json::json!(norm_id));
                if !name.is_empty() {
                    last_call_ids.insert(name, norm_id);
                }
            }

            if let Some(fr) = part
                .get_mut("functionResponse")
                .and_then(|f| f.as_object_mut())
            {
                fr.remove("thoughtSignature");
                fr.remove("thought_signature");

                let name = fr
                    .get("name")
                    .and_then(|n| n.as_str())
                    .unwrap_or("")
                    .to_string();
                let raw_id = fr.get("id").and_then(|i| i.as_str()).unwrap_or("");
                let norm_id = if raw_id.is_empty() {
                    last_call_ids
                        .get(&name)
                        .cloned()
                        .unwrap_or_else(|| format!("call_{}", uuid::Uuid::new_v4().simple()))
                } else if !raw_id.starts_with("call_") {
                    format!("call_{raw_id}")
                } else {
                    raw_id.to_string()
                };
                fr.insert("id".to_string(), serde_json::json!(norm_id));

                // Normalize response payload strictly to { "output": ... } (aligned with native HAR ground truth)
                let norm_output = if let Some(mut resp) = fr.remove("response") {
                    if let Some(resp_obj) = resp.as_object_mut() {
                        if let Some(content) = resp_obj.remove("content") {
                            if let Some(content_obj) = content.as_object()
                                && (content_obj.contains_key("output")
                                    || content_obj.contains_key("result"))
                            {
                                content
                            } else {
                                serde_json::json!({ "output": content })
                            }
                        } else if let Some(out) = resp_obj.remove("output") {
                            serde_json::json!({ "output": out })
                        } else if let Some(res) = resp_obj.remove("result") {
                            serde_json::json!({ "output": res })
                        } else {
                            serde_json::json!({ "output": resp })
                        }
                    } else {
                        serde_json::json!({ "output": resp })
                    }
                } else {
                    serde_json::json!({ "output": "" })
                };

                let final_resp = if let Some(mut map) = norm_output.as_object().cloned() {
                    if !map.contains_key("output")
                        && map.contains_key("result")
                        && let Some(r) = map.remove("result")
                    {
                        map.insert("output".to_string(), r);
                    }
                    if !map.contains_key("output") {
                        serde_json::json!({ "output": serde_json::Value::Object(map) })
                    } else {
                        serde_json::Value::Object(map)
                    }
                } else {
                    serde_json::json!({ "output": norm_output })
                };

                fr.insert("response".to_string(), final_resp);
            }
        }
    }

    // Merge consecutive tool response turns into a single content block
    let mut merged: Vec<serde_json::Value> = Vec::with_capacity(arr.len());
    for msg in arr.drain(..) {
        let is_tool_response_turn = msg
            .get("parts")
            .and_then(|p| p.as_array())
            .is_some_and(|parts| parts.iter().any(|p| p.get("functionResponse").is_some()));

        if is_tool_response_turn && let Some(prev) = merged.last_mut() {
            let prev_is_tool_response_turn = prev
                .get("parts")
                .and_then(|p| p.as_array())
                .is_some_and(|parts| parts.iter().any(|p| p.get("functionResponse").is_some()));
            let same_role = prev.get("role") == msg.get("role");

            if prev_is_tool_response_turn
                && same_role
                && let (Some(prev_parts), Some(curr_parts)) = (
                    prev.get_mut("parts").and_then(|p| p.as_array_mut()),
                    msg.get("parts").and_then(|p| p.as_array()),
                )
            {
                prev_parts.extend(curr_parts.clone());
                continue;
            }
        }
        merged.push(msg);
    }
    *arr = merged;
}

pub(crate) fn adjust_claude_thinking_config(
    gen_cfg: &mut serde_json::Map<String, serde_json::Value>,
) {
    // Vertex/Anthropic requires temperature to be in 0.0..=1.0 for Claude models.
    // When OpenAI-compatible clients send temperature > 1.0 (e.g. 2.0 or 1.5),
    // Vertex rejects with `400 temperature: range: 0..1`.
    if let Some(temp) = gen_cfg.get_mut("temperature")
        && let Some(val) = temp.as_f64()
    {
        if val > 1.0 {
            *temp = serde_json::json!(1.0);
        } else if val < 0.0 {
            *temp = serde_json::json!(0.0);
        }
    }

    if let Some(tc) = gen_cfg
        .get_mut("thinkingConfig")
        .and_then(|v| v.as_object_mut())
        && let Some(budget) = tc.get("thinkingBudget").and_then(|b| b.as_i64())
    {
        if budget <= 0 {
            gen_cfg.remove("thinkingConfig");
        } else {
            let adjusted_budget = budget.max(1024);
            tc.insert(
                "thinkingBudget".to_string(),
                serde_json::json!(adjusted_budget),
            );
            // Anthropic rejects the request with 400 INVALID_ARGUMENT when
            // `max_tokens <= thinking.budget_tokens`. Thinking tokens are
            // drawn from the same budget as the visible answer, so the output
            // ceiling must always leave room above the thinking budget. The
            // client's own max_tokens (often 4096) is smaller than the budget
            // we derive from reasoning_effort (up to 32768), so this clamp has
            // to be unconditional — not only when maxOutputTokens is absent.
            let current_max = gen_cfg
                .get("maxOutputTokens")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(0);
            if current_max <= adjusted_budget {
                gen_cfg.insert(
                    "maxOutputTokens".to_string(),
                    serde_json::json!(adjusted_budget + 1024),
                );
            }
        }
    }
}

/// Normalizes the snake_case keys the typed Gemini serializer emits into the
/// camelCase wire form Google's Cloud Code endpoint requires.
///
/// `GeminiRequest`/`GeminiGenerationConfig` are serialized from Rust structs
/// whose fields are snake_case. Any field that was not given an explicit
/// `#[serde(rename)]` reaches the wire as `generation_config`,
/// `max_output_tokens`, `top_p`, `stop_sequences`, `inline_data`, … which the
/// upstream silently ignores (it treats them as unknown fields). That made the
/// Claude thinking clamp above a no-op and produced
/// `400 max_tokens must be greater than thinking.budget_tokens`.
pub(crate) fn normalize_gemini_wire_keys(json: &mut serde_json::Value) {
    const RENAMES: [(&str, &str); 8] = [
        ("generation_config", "generationConfig"),
        ("system_instruction", "systemInstruction"),
        ("max_output_tokens", "maxOutputTokens"),
        ("stop_sequences", "stopSequences"),
        ("inline_data", "inlineData"),
        ("mime_type", "mimeType"),
        ("tool_config", "toolConfig"),
        ("safety_settings", "safetySettings"),
    ];

    let Some(obj) = json.as_object_mut() else {
        return;
    };

    for (snake, camel) in RENAMES {
        if let Some(value) = obj.remove(snake) {
            obj.entry(camel.to_string()).or_insert(value);
        }
    }

    // Nested: generationConfig and inlineData parts carry their own snake_case
    // fields that the top-level pass does not reach.
    if let Some(gen_cfg) = obj
        .get_mut("generationConfig")
        .and_then(|v| v.as_object_mut())
    {
        for (snake, camel) in [
            ("max_output_tokens", "maxOutputTokens"),
            ("stop_sequences", "stopSequences"),
            ("thinking_config", "thinkingConfig"),
        ] {
            if let Some(value) = gen_cfg.remove(snake) {
                gen_cfg.entry(camel.to_string()).or_insert(value);
            }
        }
        if let Some(tc) = gen_cfg
            .get_mut("thinkingConfig")
            .and_then(|v| v.as_object_mut())
            && let Some(value) = tc.remove("thinking_budget")
        {
            tc.entry("thinkingBudget".to_string()).or_insert(value);
        }
    }

    if let Some(contents) = obj.get_mut("contents").and_then(|v| v.as_array_mut()) {
        for content in contents {
            let Some(parts) = content.get_mut("parts").and_then(|p| p.as_array_mut()) else {
                continue;
            };
            for part in parts {
                let Some(part_obj) = part.as_object_mut() else {
                    continue;
                };
                for (snake, camel) in [
                    ("inline_data", "inlineData"),
                    ("thought_signature", "thoughtSignature"),
                    ("function_call", "functionCall"),
                    ("function_response", "functionResponse"),
                ] {
                    if let Some(value) = part_obj.remove(snake) {
                        part_obj.entry(camel.to_string()).or_insert(value);
                    }
                }
                if let Some(inline) = part_obj
                    .get_mut("inlineData")
                    .and_then(|v| v.as_object_mut())
                    && let Some(value) = inline.remove("mime_type")
                {
                    inline.entry("mimeType".to_string()).or_insert(value);
                }
            }
        }
    }
}

pub(crate) fn hash_to_antigravity_session_id(seed: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(seed.as_bytes());
    let hash = hasher.finalize();
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&hash[0..8]);
    let val = (u64::from_be_bytes(bytes) & 0x7FFF_FFFF_FFFF_FFFF) as i64;
    format!("-{val}")
}

pub(crate) fn normalize_antigravity_session_id(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.starts_with('-')
        && trimmed[1..].bytes().all(|b| b.is_ascii_digit())
        && trimmed.len() > 1
    {
        trimmed.to_string()
    } else {
        hash_to_antigravity_session_id(trimmed)
    }
}

pub(crate) fn generate_stable_antigravity_session_id(
    contents: Option<&serde_json::Value>,
) -> String {
    if let Some(contents_arr) = contents.and_then(|v| v.as_array()) {
        for msg in contents_arr {
            if msg.get("role").and_then(|r| r.as_str()) == Some("user")
                && let Some(parts) = msg.get("parts").and_then(|p| p.as_array())
            {
                for part in parts {
                    if let Some(text) = part.get("text").and_then(|t| t.as_str())
                        && !text.is_empty()
                    {
                        return hash_to_antigravity_session_id(text);
                    }
                }
            }
        }
    }
    let rand_val = (uuid::Uuid::new_v4().as_u128() as u64) & 0x7FFF_FFFF_FFFF_FFFF;
    format!("-{rand_val}")
}
