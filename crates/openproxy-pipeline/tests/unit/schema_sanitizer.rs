use super::*;
use serde_json::json;

#[test]
fn test_sanitizes_opencode_subagent_schema() {
    let mut schema = json!({
        "additionalProperties": false,
        "properties": {
            "agent": {
                "description": "The type of specialized agent",
                "type": "string"
            },
            "background": {
                "description": "Run the subagent in background",
                "type": "boolean"
            },
            "description": {
                "description": "Label",
                "type": "string"
            },
            "model": {
                "description": "Model ID",
                "type": "string"
            },
            "prompt": {
                "description": "The task",
                "type": "string"
            },
            "sessionID": {
                "description": "Continue session",
                "pattern": "^ses",
                "type": "string"
            }
        },
        "required": ["agent", "description", "prompt"],
        "type": "object"
    });

    sanitize_tool_parameters_schema(&mut schema);

    // additionalProperties: false should be removed because sessionID, model, background are optional
    assert!(
        !schema
            .as_object()
            .unwrap()
            .contains_key("additionalProperties")
    );

    // pattern: "^ses" should be stripped from sessionID
    let session_id_prop = &schema["properties"]["sessionID"];
    assert!(!session_id_prop.as_object().unwrap().contains_key("pattern"));
    assert_eq!(session_id_prop["type"], "string");

    // Required fields remain untouched
    assert_eq!(
        schema["required"],
        json!(["agent", "description", "prompt"])
    );
}

#[test]
fn test_preserves_additional_properties_false_when_all_required() {
    let mut schema = json!({
        "additionalProperties": false,
        "properties": {
            "a": { "type": "string" },
            "b": { "type": "number" }
        },
        "required": ["a", "b"],
        "type": "object"
    });

    sanitize_tool_parameters_schema(&mut schema);

    // additionalProperties: false is kept when strictly all fields are required
    assert_eq!(schema["additionalProperties"], json!(false));
}

#[test]
fn test_sanitize_tool_parameters_nested_and_flat() {
    let mut tool_nested = json!({
        "type": "function",
        "function": {
            "name": "search",
            "parameters": {
                "type": "object",
                "properties": {
                    "q": { "type": "string", "pattern": "^.*$" }
                }
            }
        }
    });
    sanitize_tool_parameters(&mut tool_nested);
    assert!(
        !tool_nested["function"]["parameters"]["properties"]["q"]
            .as_object()
            .unwrap()
            .contains_key("pattern")
    );

    let mut tool_flat = json!({
        "type": "function",
        "name": "search",
        "parameters": {
            "type": "object",
            "properties": {
                "q": { "type": "string", "pattern": "^.*$" }
            }
        }
    });
    sanitize_tool_parameters(&mut tool_flat);
    assert!(
        !tool_flat["parameters"]["properties"]["q"]
            .as_object()
            .unwrap()
            .contains_key("pattern")
    );
}
