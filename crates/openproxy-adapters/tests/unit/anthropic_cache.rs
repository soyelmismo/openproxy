use super::*;

#[test]
fn test_count_cache_controls() {
    let payload = json!({
        "tools": [
            {"name": "t1", "cache_control": {"type": "ephemeral"}},
            {"name": "t2"}
        ],
        "system": [
            {"type": "text", "text": "s1", "cache_control": {"type": "ephemeral"}}
        ],
        "messages": [
            {
                "role": "user",
                "content": [
                    {"type": "text", "text": "u1", "cache_control": {"type": "ephemeral"}},
                    {"type": "text", "text": "u2"}
                ]
            }
        ]
    });
    assert_eq!(count_cache_controls(&payload), 3);
}

#[test]
fn test_is_valid_cache_control() {
    assert!(is_valid_cache_control(&json!({"type": "ephemeral"})));
    assert!(!is_valid_cache_control(&json!({"type": "persistent"})));
    assert!(!is_valid_cache_control(&json!({"other": "field"})));
    assert!(!is_valid_cache_control(&json!("ephemeral")));
    assert!(!is_valid_cache_control(&json!(null)));
}

#[test]
fn test_string_system_prompt_gets_cache_control() {
    let mut input = json!({
        "model": "claude-3-5-sonnet",
        "system": "This is a long system prompt",
        "messages": []
    });
    ensure_anthropic_cache_control(&mut input);

    assert_eq!(
        input["system"][0]["cache_control"]["type"].as_str(),
        Some("ephemeral")
    );
}

#[test]
fn test_array_system_prompt_last_element_gets_cache_control() {
    let mut input = json!({
        "model": "claude-3-5-sonnet",
        "system": [
            {"type": "text", "text": "Part 1"},
            {"type": "text", "text": "Part 2"}
        ],
        "messages": []
    });
    ensure_anthropic_cache_control(&mut input);

    assert!(input["system"][0].get("cache_control").is_none());
    assert_eq!(
        input["system"][1]["cache_control"]["type"].as_str(),
        Some("ephemeral")
    );
}

#[test]
fn test_tools_not_auto_cached_when_system_present() {
    let mut input = json!({
        "model": "claude-3-5-sonnet",
        "tools": [
            {"name": "tool1", "description": "First tool"},
            {"name": "tool2", "description": "Second tool"}
        ],
        "system": "System prompt",
        "messages": []
    });
    ensure_anthropic_cache_control(&mut input);

    assert!(input["tools"][0].get("cache_control").is_none());
    assert!(input["tools"][1].get("cache_control").is_none());
    assert_eq!(
        input["system"][0]["cache_control"]["type"].as_str(),
        Some("ephemeral")
    );
}

#[test]
fn test_tools_fallback_when_system_absent() {
    let mut input = json!({
        "model": "claude-3-5-sonnet",
        "tools": [
            {"name": "tool1", "description": "Tool 1"},
            {"name": "tool2", "description": "Tool 2"}
        ],
        "messages": [{"role": "user", "content": "Hi"}]
    });
    ensure_anthropic_cache_control(&mut input);

    assert!(input["tools"][0].get("cache_control").is_none());
    assert_eq!(
        input["tools"][1]["cache_control"]["type"].as_str(),
        Some("ephemeral")
    );
    assert_eq!(
        input["messages"][0]["content"][0]["cache_control"]["type"].as_str(),
        Some("ephemeral")
    );
}

#[test]
fn test_messages_caching_latest_user_rolling_advances() {
    let mut input = json!({
        "model": "claude-3-5-sonnet",
        "messages": [
            {"role": "user", "content": "First user"},
            {"role": "assistant", "content": "Assistant reply"},
            {"role": "user", "content": "Second user"},
            {"role": "assistant", "content": "Assistant reply 2"},
            {"role": "user", "content": "Third user"}
        ]
    });
    ensure_anthropic_cache_control(&mut input);

    assert!(input["messages"][0].get("cache_control").is_none());
    assert!(input["messages"][2].get("cache_control").is_none());
    assert_eq!(
        input["messages"][4]["content"][0]["cache_control"]["type"].as_str(),
        Some("ephemeral")
    );
}

#[test]
fn test_messages_skip_trailing_thinking() {
    let mut input = json!({
        "messages": [
            {"role": "user", "content": "User prompt"},
            {"role": "assistant", "content": [
                {"type": "text", "text": "Assistant reply"},
                {"type": "thinking", "thinking": "Internal thought"}
            ]}
        ]
    });
    ensure_anthropic_cache_control(&mut input);

    // Assistant trailing thinking block is ineligible, so fallback to user prompt
    assert_eq!(
        input["messages"][0]["content"][0]["cache_control"]["type"].as_str(),
        Some("ephemeral")
    );
    assert!(
        input["messages"][1]["content"][1]
            .get("cache_control")
            .is_none()
    );
}

#[test]
fn test_enforce_cache_control_limit_strips_excess() {
    let mut input = json!({
        "tools": [
            {"name": "t1", "cache_control": {"type": "ephemeral"}},
            {"name": "t2", "cache_control": {"type": "ephemeral"}}
        ],
        "system": [
            {"type": "text", "text": "s1", "cache_control": {"type": "ephemeral"}},
            {"type": "text", "text": "s2", "cache_control": {"type": "ephemeral"}}
        ],
        "messages": [
            {"role": "user", "content": [
                {"type": "text", "text": "u1", "cache_control": {"type": "ephemeral"}},
                {"type": "text", "text": "u2", "cache_control": {"type": "ephemeral"}}
            ]}
        ]
    });
    assert_eq!(count_cache_controls(&input), 6);

    enforce_cache_control_limit(&mut input, 4);
    assert_eq!(count_cache_controls(&input), 4);

    // Phase 1 removes s1 (earliest system, preserving s2)
    assert!(input["system"][0].get("cache_control").is_none());
    assert!(input["system"][1].get("cache_control").is_some());

    // Phase 2 removes t1 (earliest tool, preserving t2)
    assert!(input["tools"][0].get("cache_control").is_none());
    assert!(input["tools"][1].get("cache_control").is_some());
}

#[test]
fn test_enforce_cache_control_limit_with_thread() {
    let mut input = json!({
        "thread": {"id": "thread_123"},
        "tools": [
            {"name": "t1", "cache_control": {"type": "ephemeral"}},
            {"name": "t2", "cache_control": {"type": "ephemeral"}}
        ],
        "system": [
            {"type": "text", "text": "s1", "cache_control": {"type": "ephemeral"}},
            {"type": "text", "text": "s2", "cache_control": {"type": "ephemeral"}}
        ]
    });
    assert_eq!(count_cache_controls(&input), 4);

    // Max blocks of 4 with a thread present decrements max_blocks to 3
    enforce_cache_control_limit(&mut input, 4);
    assert_eq!(count_cache_controls(&input), 3);
}
