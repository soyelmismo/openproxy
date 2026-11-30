use crate::translation::OpenAIResponse;
use serde_json::Value;

/// Checks if a JSON key represents internal reasoning metadata that should be purged
/// when `purge_reasoning` is enabled.
pub fn is_reasoning_key(k: &str) -> bool {
    k.starts_with("reasoning") || k == "thought" || k == "thinking"
}

/// Checks if a JSON key represents provider-specific telemetry.
pub fn is_internal_telemetry_key(k: &str) -> bool {
    k == "system_fingerprint" || k == "service_tier"
}

/// Checks if a JSON key represents internal reasoning or provider-specific telemetry
/// that should be stripped when response sanitization is enabled.
pub fn is_reasoning_or_internal_key(k: &str) -> bool {
    is_reasoning_key(k) || is_internal_telemetry_key(k)
}

/// Sanitizes an unary (non-streaming) `OpenAIResponse`:
/// 1. Forces `resp.model` to match `requested_model`.
/// 2. Purges internal telemetry keys from every choice's message `extra` map.
/// 3. When `purge_reasoning` is true, also purges reasoning keys.
pub fn sanitize_unary_response(
    resp: &mut OpenAIResponse,
    requested_model: &str,
    purge_reasoning: bool,
) {
    resp.model = requested_model.to_string();
    for choice in &mut resp.choices {
        choice.message.extra.retain(|k, _| {
            if is_internal_telemetry_key(k) {
                return false;
            }
            if purge_reasoning && is_reasoning_key(k) {
                return false;
            }
            true
        });
    }
}

/// Sanitizes a streaming chunk JSON string:
/// 1. Rewrites `model` to `requested_model`.
/// 2. Purges `system_fingerprint` and `service_tier`.
/// 3. If `purge_reasoning` is true, removes reasoning keys from each choice delta.
/// 4. If `purge_reasoning` is true and all choices were pure reasoning (no content, no tool_calls, no role, no finish_reason),
///    returns `None` so the entire chunk is skipped.
pub fn sanitize_streaming_chunk(
    json_str: &str,
    requested_model: &str,
    purge_reasoning: bool,
) -> Option<String> {
    let mut val: Value = match serde_json::from_str(json_str) {
        Ok(v) => v,
        Err(_) => return Some(json_str.to_string()),
    };

    let Some(obj) = val.as_object_mut() else {
        return Some(json_str.to_string());
    };

    // 1. Force requested model
    obj.insert(
        "model".to_string(),
        Value::String(requested_model.to_string()),
    );

    // 2. Remove root internal keys
    obj.remove("system_fingerprint");
    obj.remove("service_tier");

    // 3. Inspect choices
    if let Some(choices_val) = obj.get_mut("choices")
        && let Some(choices_arr) = choices_val.as_array_mut()
    {
        let had_choices = !choices_arr.is_empty();
        choices_arr.retain_mut(|c| {
            let Some(c_obj) = c.as_object_mut() else {
                return true;
            };

            let finish_reason = c_obj.get("finish_reason");
            let has_finish = finish_reason.is_some_and(|f| !f.is_null());

            if let Some(delta_val) = c_obj.get_mut("delta")
                && let Some(delta_obj) = delta_val.as_object_mut()
            {
                delta_obj.retain(|k, _| {
                    if is_internal_telemetry_key(k) {
                        return false;
                    }
                    if purge_reasoning && is_reasoning_key(k) {
                        return false;
                    }
                    true
                });

                let has_useful = delta_obj.contains_key("content")
                    || delta_obj.contains_key("tool_calls")
                    || delta_obj.contains_key("role")
                    || (!purge_reasoning && delta_obj.keys().any(|k| is_reasoning_key(k)));

                // If delta has no useful user-facing payload and there is no finish_reason, drop choice
                if purge_reasoning && !has_useful && !has_finish {
                    return false;
                }
            }
            true
        });

        // If the upstream chunk had choices but all were pure reasoning (e.g. Nous/Kimi thinking chunks),
        // drop the entire chunk frame by returning None only when purge_reasoning is enabled.
        if purge_reasoning && had_choices && choices_arr.is_empty() {
            return None;
        }
    }

    serde_json::to_string(&val).ok()
}

#[cfg(test)]
#[path = "../tests/unit/response_sanitizer.rs"]
mod tests;
