//! Typed in-place `cache_control` injection and breakpoint enforcement directly
//! on [`AnthropicRequest`], avoiding an intermediate `serde_json::to_value` DOM
//! allocation before serialization.

use crate::translation::types::{AnthropicMessage, AnthropicRequest};
use serde_json::{Value, json};

#[inline]
fn has_cache_control(val: &Value) -> bool {
    val.get("cache_control").is_some()
}

fn has_cacheable_system(system: Option<&Value>) -> bool {
    match system {
        None => false,
        Some(Value::Array(arr)) => !arr.is_empty(),
        Some(Value::String(s)) => !s.trim().is_empty(),
        _ => false,
    }
}

fn inject_tools_cache_control(tools: Option<&mut Vec<Value>>) {
    let Some(tools) = tools else {
        return;
    };
    if tools.is_empty() {
        return;
    }
    let mut last_eligible = None;
    for (idx, tool) in tools.iter().enumerate() {
        if has_cache_control(tool) {
            return;
        }
        let is_deferred = tool
            .get("defer_loading")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !is_deferred {
            last_eligible = Some(idx);
        }
    }
    if let Some(idx) = last_eligible
        && let Some(obj) = tools[idx].as_object_mut()
    {
        obj.insert("cache_control".to_string(), json!({"type": "ephemeral"}));
    }
}

fn inject_system_cache_control(system: Option<&mut Value>) {
    let Some(system) = system else {
        return;
    };
    if let Some(arr) = system.as_array_mut() {
        if arr.is_empty() || arr.iter().any(has_cache_control) {
            return;
        }
        if let Some(last_item) = arr.last_mut()
            && let Some(obj) = last_item.as_object_mut()
        {
            obj.insert("cache_control".to_string(), json!({"type": "ephemeral"}));
        }
    } else if let Some(s) = system.as_str() {
        if s.trim().is_empty() {
            return;
        }
        let text = s.to_string();
        *system = json!([{
            "type": "text",
            "text": text,
            "cache_control": {
                "type": "ephemeral"
            }
        }]);
    }
}

fn is_message_eligible_for_rolling_cache(msg: &AnthropicMessage) -> bool {
    if msg.content.is_string() {
        return true;
    }
    let Some(arr) = msg.content.as_array() else {
        return false;
    };
    if arr.is_empty() {
        return false;
    }
    if msg.role != "assistant" {
        return true;
    }
    let Some(last_block) = arr.last() else {
        return false;
    };
    let typ = last_block.get("type").and_then(Value::as_str).unwrap_or("");
    typ != "thinking" && typ != "redacted_thinking"
}

fn inject_messages_cache_control(messages: &mut [AnthropicMessage]) {
    if messages.is_empty() {
        return;
    }
    let last_message_index = messages.len() - 1;
    let mut last_eligible_index = None;
    for (idx, msg) in messages.iter().enumerate() {
        if msg.role != "user" && msg.role != "assistant" {
            continue;
        }
        if is_message_eligible_for_rolling_cache(msg) {
            last_eligible_index = Some(idx);
        }
    }

    if last_eligible_index.is_some() {
        let final_msg = &messages[last_message_index];
        if final_msg.role == "system"
            && let Some(s) = final_msg.content.as_str()
            && !s.trim().is_empty()
        {
            let text = s.to_string();
            messages[last_message_index].content = json!([{
                "type": "text",
                "text": text,
                "cache_control": {
                    "type": "ephemeral"
                }
            }]);
            return;
        }
    }

    let Some(eligible_idx) = last_eligible_index else {
        return;
    };
    let msg = &mut messages[eligible_idx];
    if msg
        .content
        .as_array()
        .is_some_and(|arr| arr.iter().any(has_cache_control))
    {
        return;
    }
    if let Some(arr) = msg.content.as_array_mut() {
        if let Some(last_block) = arr.last_mut()
            && let Some(obj) = last_block.as_object_mut()
        {
            obj.insert("cache_control".to_string(), json!({"type": "ephemeral"}));
        }
    } else if let Some(s) = msg.content.as_str() {
        let text = s.to_string();
        msg.content = json!([{
            "type": "text",
            "text": text,
            "cache_control": {
                "type": "ephemeral"
            }
        }]);
    }
}

fn count_cache_controls(req: &AnthropicRequest) -> usize {
    let mut count = 0usize;
    if let Some(tools) = &req.tools {
        count += tools.iter().filter(|t| has_cache_control(t)).count();
    }
    if let Some(arr) = req.system.as_ref().and_then(Value::as_array) {
        count += arr.iter().filter(|s| has_cache_control(s)).count();
    }
    for msg in &req.messages {
        if let Some(arr) = msg.content.as_array() {
            count += arr.iter().filter(|b| has_cache_control(b)).count();
        }
    }
    count
}

fn strip_from_slice_preserving_last(items: &mut [Value], excess: &mut usize) {
    let Some(last_idx) = items.iter().rposition(has_cache_control) else {
        return;
    };
    for (idx, item) in items.iter_mut().enumerate() {
        if *excess == 0 {
            break;
        }
        if idx == last_idx {
            continue;
        }
        if let Some(obj) = item.as_object_mut()
            && obj.remove("cache_control").is_some()
        {
            *excess -= 1;
        }
    }
}

fn strip_all_from_slice(items: &mut [Value], excess: &mut usize) {
    for item in items.iter_mut() {
        if *excess == 0 {
            break;
        }
        if let Some(obj) = item.as_object_mut()
            && obj.remove("cache_control").is_some()
        {
            *excess -= 1;
        }
    }
}

/// Applies default Anthropic cache breakpoints and enforces `max_blocks`
/// directly on `AnthropicRequest` without an intermediate `serde_json::Value`.
pub(super) fn apply_typed_anthropic_cache_control(
    req: &mut AnthropicRequest,
    mut max_blocks: usize,
) {
    if !has_cacheable_system(req.system.as_ref()) {
        inject_tools_cache_control(req.tools.as_mut());
    }
    inject_system_cache_control(req.system.as_mut());
    inject_messages_cache_control(&mut req.messages);

    if req.extra.get("thread").is_some_and(|t| !t.is_null()) && max_blocks > 0 {
        max_blocks -= 1;
    }

    let total = count_cache_controls(req);
    if total <= max_blocks {
        return;
    }
    let mut excess = total - max_blocks;

    // Phase 1: earliest system blocks (preserving the last one)
    if let Some(system) = req.system.as_mut().and_then(Value::as_array_mut) {
        strip_from_slice_preserving_last(system, &mut excess);
    }
    if excess == 0 {
        return;
    }

    // Phase 2: earliest tool blocks (preserving the last one)
    if let Some(tools) = req.tools.as_mut() {
        strip_from_slice_preserving_last(tools, &mut excess);
    }
    if excess == 0 {
        return;
    }

    // Phase 3: message content blocks earliest-first
    for msg in &mut req.messages {
        if excess == 0 {
            break;
        }
        if let Some(arr) = msg.content.as_array_mut() {
            strip_all_from_slice(arr, &mut excess);
        }
    }
    if excess == 0 {
        return;
    }

    // Phase 4: remaining system blocks
    if let Some(system) = req.system.as_mut().and_then(Value::as_array_mut) {
        strip_all_from_slice(system, &mut excess);
    }
    if excess == 0 {
        return;
    }

    // Phase 5: remaining tool blocks
    if let Some(tools) = req.tools.as_mut() {
        strip_all_from_slice(tools, &mut excess);
    }
}
