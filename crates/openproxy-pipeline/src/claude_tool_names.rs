//! Tool-name restoration for the Claude Code provider.
//!
//! The Claude Code adapter renames the client's tool names to TitleCase before
//! dispatch (upstreams reject agent clients partly by the shape of the tool
//! names, see `claude_code::cloaking`). The response therefore carries the
//! renamed names: every `tool_use` name is mapped back here to what the client
//! originally sent, so the client can still dispatch the tool it declared.

use openproxy_adapters::adapters::claude_code::cloaking::build_tool_rename_map_from_names;
use std::collections::HashMap;

/// Builds the cloaked -> original map from the client's tool list, or `None`
/// when no name was renamed.
pub fn build_restore_map(req: &crate::PipelineRequest) -> Option<HashMap<String, String>> {
    let tools = req.openai_request.tools.as_deref()?;
    build_restore_map_from_tools(tools)
}

/// Same map, straight from the OpenAI-shaped tool list, so it can be built and
/// tested without a full `PipelineRequest`.
pub fn build_restore_map_from_tools(
    tools: &[serde_json::Value],
) -> Option<HashMap<String, String>> {
    let forward = build_tool_rename_map_from_names(tools.iter().filter_map(openai_tool_name));
    if forward.is_empty() {
        return None;
    }
    Some(
        forward
            .into_iter()
            .map(|(original, cloaked)| (cloaked, original))
            .collect(),
    )
}

fn openai_tool_name(tool: &serde_json::Value) -> Option<&str> {
    tool.get("function")
        .and_then(|f| f.get("name"))
        .and_then(|n| n.as_str())
}

/// Restores the original tool names of a translated OpenAI response in place.
pub fn restore_response_tool_names(
    resp: &mut crate::translation::OpenAIResponse,
    map: &HashMap<String, String>,
) {
    for choice in &mut resp.choices {
        let Some(tool_calls) = choice.message.tool_calls.as_mut() else {
            continue;
        };
        for call in tool_calls {
            let Some(function) = call.get_mut("function").and_then(|f| f.as_object_mut()) else {
                continue;
            };
            if let Some(name) = function.get("name").and_then(|n| n.as_str())
                && let Some(original) = map.get(name)
            {
                function.insert(
                    "name".to_string(),
                    serde_json::Value::String(original.clone()),
                );
            }
        }
    }
}

/// Restores the original tool names inside a translated SSE chunk payload
/// (`choices[].delta.tool_calls[].function.name`) in place.
pub fn restore_chunk_tool_names(payload: &mut serde_json::Value, map: &HashMap<String, String>) {
    let Some(choices) = payload.get_mut("choices").and_then(|c| c.as_array_mut()) else {
        return;
    };
    for choice in choices {
        let Some(delta) = choice.get_mut("delta").and_then(|d| d.as_object_mut()) else {
            continue;
        };
        let Some(tool_calls) = delta.get_mut("tool_calls").and_then(|t| t.as_array_mut()) else {
            continue;
        };
        for call in tool_calls {
            let Some(function) = call.get_mut("function").and_then(|f| f.as_object_mut()) else {
                continue;
            };
            if let Some(name) = function.get("name").and_then(|n| n.as_str())
                && let Some(original) = map.get(name)
            {
                function.insert(
                    "name".to_string(),
                    serde_json::Value::String(original.clone()),
                );
            }
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/claude_tool_names.rs"]
mod tests;
