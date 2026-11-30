use serde_json::Value;
use std::collections::HashSet;

/// Sanitizes JSON Schema for tool parameters to prevent grammar/FSM sampler traps
/// and stay compatible with OpenAI Structured Outputs / Codex Responses API.
/// Strips regex `"pattern"` (unsupported, and a token trap such as OpenCode's
/// `pattern: "^ses"`) and relaxes `"additionalProperties": false` when optional
/// properties exist (OpenAI forces every defined property to be emitted).
const MAX_SCHEMA_RECURSION_DEPTH: usize = 64;

pub fn sanitize_tool_parameters_schema(root: &mut Value) {
    let mut stack = vec![(root, 0usize)];
    while let Some((val, depth)) = stack.pop() {
        if depth >= MAX_SCHEMA_RECURSION_DEPTH {
            continue;
        }
        let Some(obj) = val.as_object_mut() else {
            continue;
        };

        obj.remove("pattern");

        if let Some(add_props) = obj.get("additionalProperties")
            && add_props.as_bool() == Some(false)
            && let Some(props) = obj.get("properties").and_then(|p| p.as_object())
        {
            let req_set: Option<HashSet<&str>> = obj
                .get("required")
                .and_then(|r| r.as_array())
                .map(|arr| arr.iter().filter_map(|v| v.as_str()).collect());

            let has_optional_props = match req_set {
                Some(reqs) => props.keys().any(|k| !reqs.contains(k.as_str())),
                None => !props.is_empty(),
            };

            if has_optional_props {
                obj.remove("additionalProperties");
            }
        }

        for (key, child) in obj.iter_mut() {
            match key.as_str() {
                "properties" => {
                    if let Value::Object(props) = child {
                        for prop_val in props.values_mut() {
                            stack.push((prop_val, depth + 1));
                        }
                    }
                }
                "items" => stack.push((child, depth + 1)),
                "anyOf" | "allOf" | "oneOf" => {
                    if let Value::Array(arr) = child {
                        for sub in arr.iter_mut() {
                            stack.push((sub, depth + 1));
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

/// Sanitizes the `parameters` schema of a tool object in-place.
/// Handles both standard OpenAI tool format (`tool.function.parameters`)
/// and flat tool format (`tool.parameters`).
pub fn sanitize_tool_parameters(tool: &mut Value) {
    let Some(obj) = tool.as_object_mut() else {
        return;
    };
    if let Some(func) = obj.get_mut("function").and_then(|f| f.as_object_mut()) {
        if let Some(params) = func.get_mut("parameters") {
            sanitize_tool_parameters_schema(params);
        }
    } else if let Some(params) = obj.get_mut("parameters") {
        sanitize_tool_parameters_schema(params);
    }
}

#[cfg(test)]
#[path = "../tests/unit/schema_sanitizer.rs"]
mod tests;
