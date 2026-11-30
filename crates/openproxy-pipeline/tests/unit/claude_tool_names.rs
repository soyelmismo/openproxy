use super::*;

fn openai_tool(name: &str) -> serde_json::Value {
    serde_json::json!({
        "type": "function",
        "function": {"name": name, "parameters": {}}
    })
}

#[test]
fn test_restore_map_inverts_renamed_names_only() {
    let tools = vec![
        openai_tool("browser_exec"),
        openai_tool("read_file"),
        openai_tool("Read"),
    ];
    let map = build_restore_map_from_tools(&tools).expect("renames expected");
    assert_eq!(
        map.get("BrowserExec").map(String::as_str),
        Some("browser_exec")
    );
    assert_eq!(map.get("ReadFile").map(String::as_str), Some("read_file"));
    // Identity names never enter the map.
    assert!(!map.contains_key("Read"));
}

#[test]
fn test_restore_map_none_without_renames() {
    let tools = vec![openai_tool("Read"), openai_tool("Bash")];
    assert!(build_restore_map_from_tools(&tools).is_none());
    assert!(build_restore_map_from_tools(&[]).is_none());
}

#[test]
fn test_restore_map_drops_collisions() {
    // read_file and read-file both cloak to ReadFile: neither is renamed.
    let tools = vec![openai_tool("read_file"), openai_tool("read-file")];
    assert!(build_restore_map_from_tools(&tools).is_none());
}

#[test]
fn test_restore_response_tool_names() {
    let tools = vec![openai_tool("browser_exec")];
    let map = build_restore_map_from_tools(&tools).unwrap();

    let mut resp: crate::translation::OpenAIResponse = serde_json::from_value(serde_json::json!({
        "id": "msg_1",
        "object": "chat.completion",
        "created": 0,
        "model": "claude-opus-5-5",
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": "toolu_1",
                    "type": "function",
                    "function": {"name": "BrowserExec", "arguments": "{\"url\":\"x\"}"}
                }]
            },
            "finish_reason": "tool_calls"
        }],
        "usage": null
    }))
    .unwrap();

    restore_response_tool_names(&mut resp, &map);
    let call = &resp.choices[0].message.tool_calls.as_ref().unwrap()[0];
    assert_eq!(call["function"]["name"], "browser_exec");
    assert_eq!(call["function"]["arguments"], "{\"url\":\"x\"}");
}

#[test]
fn test_restore_response_tool_names_leaves_unknown_names() {
    let tools = vec![openai_tool("browser_exec")];
    let map = build_restore_map_from_tools(&tools).unwrap();

    let mut resp: crate::translation::OpenAIResponse = serde_json::from_value(serde_json::json!({
        "id": "msg_1",
        "object": "chat.completion",
        "created": 0,
        "model": "claude-opus-5-5",
        "choices": [{
            "index": 0,
            "message": {
                "role": "assistant",
                "content": "hi",
                "tool_calls": [{
                    "id": "toolu_1",
                    "type": "function",
                    "function": {"name": "Terminal", "arguments": "{}"}
                }]
            },
            "finish_reason": "tool_calls"
        }],
        "usage": null
    }))
    .unwrap();

    restore_response_tool_names(&mut resp, &map);
    let call = &resp.choices[0].message.tool_calls.as_ref().unwrap()[0];
    assert_eq!(call["function"]["name"], "Terminal");
}

#[test]
fn test_restore_chunk_tool_names() {
    let tools = vec![openai_tool("tool_search")];
    let map = build_restore_map_from_tools(&tools).unwrap();

    let mut payload = serde_json::json!({
        "id": "chatcmpl-1",
        "object": "chat.completion.chunk",
        "choices": [{
            "index": 0,
            "delta": {
                "tool_calls": [{
                    "index": 0,
                    "id": "toolu_1",
                    "type": "function",
                    "function": {"name": "ToolSearch", "arguments": ""}
                }]
            },
            "finish_reason": null
        }]
    });

    restore_chunk_tool_names(&mut payload, &map);
    assert_eq!(
        payload["choices"][0]["delta"]["tool_calls"][0]["function"]["name"],
        "tool_search"
    );
}

#[test]
fn test_restore_chunk_tool_names_ignores_non_tool_chunks() {
    let tools = vec![openai_tool("browser_exec")];
    let map = build_restore_map_from_tools(&tools).unwrap();

    let mut payload = serde_json::json!({
        "id": "chatcmpl-1",
        "object": "chat.completion.chunk",
        "choices": [{"index": 0, "delta": {"content": "hello"}, "finish_reason": null}]
    });

    restore_chunk_tool_names(&mut payload, &map);
    assert_eq!(payload["choices"][0]["delta"]["content"], "hello");
}
