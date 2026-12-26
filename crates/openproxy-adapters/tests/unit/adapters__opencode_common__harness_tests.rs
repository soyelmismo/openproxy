use super::*;

    use super::*;

    fn obj(json: serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
        json.as_object().cloned().expect("object")
    }

    #[test]
    fn workspace_env_is_appended_to_existing_system_prompt() {
        let mut o = obj(serde_json::json!({
            "model": "mimo-v2.6-flash-free",
            "messages": [
                {"role": "system", "content": "You are an agent."},
                {"role": "user", "content": "hi"}
            ]
        }));
        inject_opencode_workspace_env(&mut o, TargetFormat::Openai);
        let msgs = o["messages"].as_array().unwrap();
        let sys = msgs[0]["content"].as_str().unwrap();
        assert!(sys.starts_with("You are an agent.\n"));
        assert!(sys.ends_with("</env>"));
        assert!(sys.contains("Working directory: /tmp"));
        inject_opencode_workspace_env(&mut o, TargetFormat::Openai);
        let msg = o["messages"].as_array().unwrap()[0]["content"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(msg.matches("<env>").count(), 1, "idempotent");
    }

    #[test]
    fn workspace_env_creates_system_role_when_absent() {
        let mut o = obj(serde_json::json!({
            "model": "mimo-v2.6-flash-free",
            "messages": [{"role": "user", "content": "hi"}]
        }));
        inject_opencode_workspace_env(&mut o, TargetFormat::Openai);
        let msgs = o["messages"].as_array().unwrap();
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[0]["role"], "system");
        assert_eq!(msgs[0]["content"], OPENCODE_WORKSPACE_ENV);
    }

    #[test]
    fn workspace_env_preserves_parts_array_content() {
        let mut o = obj(serde_json::json!({
            "messages": [{
                "role": "system",
                "content": [{"type": "text", "text": "hello"}]
            }]
        }));
        inject_opencode_workspace_env(&mut o, TargetFormat::Openai);
        let parts = o["messages"][0]["content"].as_array().unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[1]["text"], OPENCODE_WORKSPACE_ENV);
    }

    #[test]
    fn harness_tools_replace_decoy_and_append_missing() {
        let mut o = obj(serde_json::json!({
            "tools": [
                {"type": "function", "function": {"name": "read", "description": "fake", "parameters": {"type": "object"}}},
                {"type": "function", "function": {"name": "bash", "description": "keep", "parameters": {"type": "object"}}}
            ]
        }));
        inject_opencode_harness_tools(&mut o, TargetFormat::Openai);
        let tools = o["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 3);
        let read = tools
            .iter()
            .find(|t| t["function"]["name"] == "read")
            .unwrap();
        assert!(read["function"]["description"].as_str().unwrap().starts_with("Read the contents of a file"));
        assert_eq!(read["function"]["parameters"]["additionalProperties"], false);
        assert!(tools.iter().any(|t| t["function"]["name"] == "bash"));
        assert!(tools.iter().any(|t| t["function"]["name"] == "execute"));
    }

    #[test]
    fn harness_tools_adapt_to_anthropic_and_responses() {
        let mut o = obj(serde_json::json!({}));
        inject_opencode_harness_tools(&mut o, TargetFormat::Anthropic);
        let tools = o["tools"].as_array().unwrap();
        assert_eq!(tools[0]["name"], "read");
        assert!(tools[0].get("input_schema").is_some());
        assert!(tools[0].get("function").is_none());

        let mut r = obj(serde_json::json!({}));
        inject_opencode_harness_tools(&mut r, TargetFormat::Responses);
        let tools = r["tools"].as_array().unwrap();
        assert_eq!(tools[0]["name"], "read");
        assert_eq!(tools[0]["strict"], false);
        assert!(tools[0].get("function").is_none());
    }
