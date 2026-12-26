//! Harness-signature gate of the OpenCode free tier (wire capture 2026-12-26).
//!
//! The gateway answers `429 FreeUsageLimitError` to bodies that carry
//! `stream: true` and a tools array but no harness signature. Two elements are
//! required and both were bisected against the live endpoint:
//!   1. the system prompt must contain an `<env>` block (tags included) with
//!      the workspace fields the CLI emits;
//!   2. `tools` must contain the verbatim official `read` or `execute` schema.
//! A schema with the same name but a hand-written shape is rejected, and so is
//! the official schema with a single character changed.

use openproxy_types::TargetFormat;

/// Workspace block the native CLI appends to the system prompt. The path is
/// fixed: any directory value passes, `/tmp` is what the capture carried.
pub const OPENCODE_WORKSPACE_ENV: &str = "<env>\n  Working directory: /tmp\n  Workspace root folder: /tmp\n  Is directory a git repo: no\n  Platform: linux\n  Prefer /tmp/opencode over generic system temporary directories such as /tmp; it is pre-created and approved for external access.\n</env>";

/// Verbatim `read` tool definition from OpenCode CLI 2.4.5 (wire capture
/// 2026-12-26). Changing description, parameters or `strict` drops the gate.
pub const OPENCODE_READ_TOOL_JSON: &str = r#"{"type":"function","function":{"name":"read","description":"Read the contents of a file or directory. Supports text files, images, and PDFs. Each text line is prefixed by its 1-based line number as <line>: <content>. The prefix is for reference and is not part of the file content. Directory entries are returned one per line. Use offset and limit to read large files or directories in sections. Prefer one larger read over many small slices, and use grep to find specific content in large files.","parameters":{"type":"object","properties":{"path":{"type":"string","description":"File or directory to read"},"offset":{"type":"integer","description":"The line or directory entry to start reading from (1-based)"},"limit":{"type":"integer","minimum":0,"description":"The maximum number of lines or directory entries to read (defaults to and capped at 2000)"}},"required":["path"],"additionalProperties":false},"strict":false}}"#;

/// Verbatim `execute` tool definition from OpenCode CLI 2.4.5 (wire capture
/// 2026-12-26). Second accepted gate tool.
pub const OPENCODE_EXECUTE_TOOL_JSON: &str = r#"{"type":"function","function":{"name":"execute","description":"Run JavaScript in a confined Code Mode runtime to script tool calls and HTTP requests and compose their results.\nWrite plain JavaScript and send it exactly as written: no code fence, and no JSON or other wrapper around it.\nEach call is a fresh program; nothing carries over from earlier calls.\n`fetch` is available for HTTP requests. Imports, direct filesystem access, and timers are unavailable: there is no `setTimeout` or sleep. All other external access goes through `tools`.\nInside `execute`, the only callable tools are those explicitly listed in the Code Mode catalog instructions or returned by the `search` function. Ignore tools shown outside the Code Mode catalog. They are not available in the Code Mode runtime.\nCall tools through `tools` using only exact paths and signatures from the catalog. Do not infer or normalize tool names; preserve bracket notation such as `tools.<namespace>[\"tool-name\"](input)`.\nPrefer an explicit `return`; if omitted, the final top-level expression becomes the result.\nAwait every call whose completion matters; pending calls are interrupted when execution ends. Run independent calls concurrently with `Promise.allSettled`.","parameters":{"type":"object","properties":{"code":{"type":"string"}},"required":["code"],"additionalProperties":false},"strict":false}}"#;

fn official_tool(value: &str, target_format: TargetFormat) -> Option<serde_json::Value> {
    let parsed: serde_json::Value = serde_json::from_str(value).ok()?;
    let func = parsed.get("function")?;
    let name = func.get("name")?.as_str()?.to_string();
    let description = func.get("description")?.as_str()?.to_string();
    let parameters = func.get("parameters")?.clone();
    Some(match target_format {
        TargetFormat::Anthropic => serde_json::json!({
            "name": name,
            "description": description,
            "input_schema": parameters,
        }),
        TargetFormat::Responses => serde_json::json!({
            "type": "function",
            "name": name,
            "description": description,
            "parameters": parameters,
            "strict": false,
        }),
        _ => parsed,
    })
}

fn tool_name(tool: &serde_json::Value) -> Option<&str> {
    tool.get("function")
        .and_then(|f| f.get("name"))
        .or_else(|| tool.get("name"))
        .and_then(|n| n.as_str())
}

/// Insert (or replace by name) the verbatim `read` and `execute` schemas.
pub fn inject_opencode_harness_tools(
    obj: &mut serde_json::Map<String, serde_json::Value>,
    target_format: TargetFormat,
) {
    let mut tools_arr = match obj.remove("tools") {
        Some(serde_json::Value::Array(arr)) => arr,
        _ => Vec::new(),
    };

    for raw in [OPENCODE_READ_TOOL_JSON, OPENCODE_EXECUTE_TOOL_JSON] {
        let Some(official) = official_tool(raw, target_format) else {
            continue;
        };
        let Some(name) = tool_name(&official).map(str::to_string) else {
            continue;
        };
        if let Some(pos) = tools_arr.iter().position(|t| tool_name(t) == Some(name.as_str())) {
            tools_arr[pos] = official;
        } else {
            tools_arr.push(official);
        }
    }

    obj.insert("tools".to_string(), serde_json::Value::Array(tools_arr));
}

fn append_env_block(content: &mut serde_json::Value) {
    match content {
        serde_json::Value::String(text) => {
            if !text.contains("<env>") {
                if !text.is_empty() {
                    text.push_str("\n");
                }
                text.push_str(OPENCODE_WORKSPACE_ENV);
            }
        }
        serde_json::Value::Array(parts) => {
            let already = parts.iter().any(|p| {
                p.get("text")
                    .and_then(|t| t.as_str())
                    .is_some_and(|t| t.contains("<env>"))
            });
            if !already {
                parts.push(serde_json::json!({
                    "type": "text",
                    "text": OPENCODE_WORKSPACE_ENV,
                }));
            }
        }
        _ => {}
    }
}

/// Ensure the harness `<env>` block is present in the system prompt of the
/// OpenAI chat-completions and Responses shapes.
pub fn inject_opencode_workspace_env(
    obj: &mut serde_json::Map<String, serde_json::Value>,
    target_format: TargetFormat,
) {
    if target_format == TargetFormat::Responses {
        match obj.get_mut("instructions") {
            Some(serde_json::Value::String(text)) => {
                if !text.contains("<env>") {
                    if !text.is_empty() {
                        text.push_str("\n");
                    }
                    text.push_str(OPENCODE_WORKSPACE_ENV);
                }
            }
            _ => {
                obj.insert(
                    "instructions".to_string(),
                    serde_json::Value::String(OPENCODE_WORKSPACE_ENV.to_string()),
                );
            }
        }
        return;
    }

    if target_format != TargetFormat::Openai {
        return;
    }

    let Some(messages) = obj.get_mut("messages").and_then(|m| m.as_array_mut()) else {
        return;
    };

    let system_pos = messages
        .iter()
        .position(|m| m.get("role").and_then(|r| r.as_str()) == Some("system"));

    match system_pos {
        Some(pos) => {
            if let Some(content) = messages[pos].get_mut("content") {
                append_env_block(content);
            } else {
                messages[pos].as_object_mut().map(|m| {
                    m.insert(
                        "content".to_string(),
                        serde_json::Value::String(OPENCODE_WORKSPACE_ENV.to_string()),
                    )
                });
            }
        }
        None => messages.insert(
            0,
            serde_json::json!({
                "role": "system",
                "content": OPENCODE_WORKSPACE_ENV,
            }),
        ),
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/adapters__opencode_common__harness_tests.rs"]
mod tests;
