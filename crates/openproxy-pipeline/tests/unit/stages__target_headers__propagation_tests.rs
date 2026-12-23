use super::*;

#[test]
fn explicit_claude_session_survives_provider_header_propagation() {
    let session = "123e4567-e89b-42d3-a456-426614174000";
    let request_headers =
        std::collections::BTreeMap::from([("X-Claude-Code-Session-Id".into(), session.into())]);
    let mut headers = vec![];
    propagate_provider_target_headers(
        &mut headers,
        "claude-code",
        "claude-code",
        &request_headers,
        &openproxy_types::OpenAIRequest::default(),
        None,
    );
    assert_eq!(
        headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case("x-claude-code-session-id"))
            .map(|(_, value)| value.as_str()),
        Some(session),
    );
}

#[test]
fn opencode_headers_drop_credential_shaped_names() {
    let mut headers = vec![("Authorization".into(), "Bearer upstream-secret".into())];
    let req = std::collections::BTreeMap::from([
        ("x-opencode-api-key".into(), "client-key".into()),
        ("x-opencode-token".into(), "client-tok".into()),
        ("x-opencode-auth".into(), "client-auth".into()),
        ("x-opencode-secret".into(), "client-sec".into()),
        ("x-opencode-custom-flag".into(), "ok".into()),
    ]);
    propagate_opencode_headers(
        &mut headers,
        &req,
        &openproxy_types::OpenAIRequest::default(),
    );
    for bad in [
        "x-opencode-api-key",
        "x-opencode-token",
        "x-opencode-auth",
        "x-opencode-secret",
    ] {
        assert!(
            !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case(bad)),
            "{bad} leaked"
        );
    }
    assert!(
        headers
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("x-opencode-custom-flag") && v == "ok")
    );
}

#[test]
fn test_propagate_codebuddy_headers() {
    let mut headers = vec![
        ("x-ide-type".into(), "CLI".into()),
        ("x-product".into(), "SaaS".into()),
        ("Authorization".into(), "Bearer secret".into()),
    ];
    let mut req_headers = std::collections::BTreeMap::new();
    req_headers.insert("x-codebuddy-task-id".into(), "task-cb-42".into());
    req_headers.insert("x-ide-version".into(), "2.160.0".into());
    req_headers.insert("x-agent-intent".into(), "ask".into());
    req_headers.insert("codebuddy-session".into(), "sess-1".into());
    req_headers.insert(
        "user-agent".into(),
        "CodeBuddy/2.170.0 (Darwin; x64)".into(),
    );
    req_headers.insert("x-codebuddy-session-id".into(), "cb-sess-99".into());

    let openai_req = openproxy_types::OpenAIRequest {
        model: "hy3".into(),
        messages: vec![],
        temperature: None,
        max_tokens: None,
        top_p: None,
        stop: None,
        stream: false,
        tools: None,
        tool_choice: None,
        extra: Default::default(),
        top_k: None,
        user: None,
    };
    propagate_codebuddy_headers(&mut headers, &req_headers, &openai_req);

    let find = |key: &str| {
        headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    };

    assert_eq!(find("x-codebuddy-task-id"), Some("task-cb-42"));
    assert_eq!(find("x-ide-version"), Some("2.160.0"));
    assert_eq!(find("x-agent-intent"), Some("ask"));
    assert_eq!(find("codebuddy-session"), Some("sess-1"));
    assert_eq!(find("Authorization"), Some("Bearer secret"));
    assert_eq!(find("User-Agent"), Some("CodeBuddy/2.170.0 (Darwin; x64)"));
    assert_eq!(find("x-conversation-id"), Some("cb-sess-99"));

    // Verify fallback derives stable deterministic UUID from root user message
    let mut headers_fallback = vec![];
    let empty_headers = std::collections::BTreeMap::new();
    let openai_req_with_user = openproxy_types::OpenAIRequest {
        model: "hy3".into(),
        messages: vec![openproxy_types::OpenAIMessage {
            role: "user".into(),
            content: Some(serde_json::json!("Hello, analyze this repo")),
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extra: Default::default(),
        }],
        temperature: None,
        max_tokens: None,
        top_p: None,
        stop: None,
        stream: false,
        tools: None,
        tool_choice: None,
        extra: Default::default(),
        top_k: None,
        user: None,
    };
    propagate_codebuddy_headers(&mut headers_fallback, &empty_headers, &openai_req_with_user);
    let conv_id = headers_fallback
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("x-conversation-id"))
        .map(|(_, v)| v.as_str())
        .unwrap();
    assert!(!conv_id.is_empty());

    // Subsequent turn with same root user message produces the exact same X-Conversation-ID
    let mut headers_turn2 = vec![];
    let mut openai_req_turn2 = openai_req_with_user.clone();
    openai_req_turn2
        .messages
        .push(openproxy_types::OpenAIMessage {
            role: "assistant".into(),
            content: Some(serde_json::json!("Here is the analysis")),
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extra: Default::default(),
        });
    openai_req_turn2
        .messages
        .push(openproxy_types::OpenAIMessage {
            role: "user".into(),
            content: Some(serde_json::json!("Now run tests")),
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extra: Default::default(),
        });
    propagate_codebuddy_headers(&mut headers_turn2, &empty_headers, &openai_req_turn2);
    let conv_id_turn2 = headers_turn2
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("x-conversation-id"))
        .map(|(_, v)| v.as_str())
        .unwrap();
    assert_eq!(
        conv_id, conv_id_turn2,
        "multi-turn conversation must share same X-Conversation-ID"
    );
}

#[test]
fn test_propagate_claude_headers() {
    let mut headers = vec![
        (
            "anthropic-beta".into(),
            "oauth-2025-04-20,claude-code-20250219".into(),
        ),
        ("x-claude-code-session-id".into(), "default-session".into()),
    ];
    let mut req_headers = std::collections::BTreeMap::new();
    req_headers.insert(
        "anthropic-beta".into(),
        "claude-code-20250219,context-1m-2025-08-07".into(),
    );
    req_headers.insert(
        "x-claude-code-session-id".into(),
        "custom-session-123".into(),
    );
    req_headers.insert("x-client-request-id".into(), "client-req-456".into());
    req_headers.insert(
        "user-agent".into(),
        "claude-cli/2.1.290 (external, cli)".into(),
    );
    req_headers.insert("x-app".into(), "cli".into());
    req_headers.insert("x-stainless-package-version".into(), "0.115.0".into());
    req_headers.insert("anthropic-version".into(), "2024-01-01".into());

    propagate_claude_headers(&mut headers, &req_headers);

    let find = |k: &str| {
        headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(k))
            .map(|(_, v)| v.as_str())
    };

    assert_eq!(
        find("anthropic-beta"),
        Some("oauth-2025-04-20,claude-code-20250219,context-1m-2025-08-07")
    );
    assert_eq!(find("x-claude-code-session-id"), Some("custom-session-123"));
    assert_eq!(find("x-client-request-id"), Some("client-req-456"));
    assert_eq!(
        find("user-agent"),
        Some("claude-cli/2.1.290 (external, cli)")
    );
    assert_eq!(find("x-stainless-package-version"), Some("0.115.0"));
    assert_eq!(find("anthropic-version"), Some("2024-01-01"));
}

#[test]
fn non_native_sdk_headers_do_not_override_provider_profile() {
    for user_agent in ["Hermes/1.0", "claude-cli/2.1.290 (external, cli)"] {
        let mut headers = vec![
            ("User-Agent".into(), "provider-profile".into()),
            ("x-stainless-runtime".into(), "node".into()),
            ("anthropic-version".into(), "2023-06-01".into()),
            ("x-app".into(), "cli".into()),
        ];
        let request_headers = std::collections::BTreeMap::from([
            ("user-agent".into(), user_agent.into()),
            ("x-stainless-runtime".into(), "python".into()),
            ("anthropic-version".into(), "invalid".into()),
            ("x-app".into(), "unrelated-app".into()),
        ]);
        let expected = headers.clone();
        propagate_claude_headers(&mut headers, &request_headers);
        assert_eq!(headers, expected);
    }
}

#[test]
fn sensitive_identity_and_forwarding_headers_are_blocked() {
    for blocked in [
        "cookie",
        "x-cookie-session",
        "x-tenant-id",
        "host",
        "x-forwarded-for",
        "x-forwarded-host",
        "x-real-ip",
    ] {
        assert!(
            super::is_credential_header_name(blocked),
            "expected {blocked} to be blocked"
        );
    }
    assert!(!super::is_credential_header_name("x-stainless-os"));
    assert!(!super::is_credential_header_name("anthropic-version"));
}

#[test]
fn dangerous_direct_browser_access_requires_native_cli() {
    let mut non_native_req = std::collections::BTreeMap::new();
    non_native_req.insert(
        "anthropic-dangerous-direct-browser-access".to_string(),
        "true".to_string(),
    );

    let mut non_native_headers = Vec::new();
    super::propagate_claude_headers(&mut non_native_headers, &non_native_req);
    assert!(
        non_native_headers.is_empty(),
        "non-native client must not inject anthropic-dangerous-direct-browser-access"
    );

    let mut native_req = std::collections::BTreeMap::new();
    native_req.insert("user-agent".to_string(), "claude-cli/1.0.0".to_string());
    native_req.insert("x-app".to_string(), "cli".to_string());
    native_req.insert(
        "anthropic-dangerous-direct-browser-access".to_string(),
        "true".to_string(),
    );

    let mut native_headers = Vec::new();
    super::propagate_claude_headers(&mut native_headers, &native_req);
    assert!(native_headers.iter().any(|(k, v)| {
        k.eq_ignore_ascii_case("anthropic-dangerous-direct-browser-access") && v == "true"
    }));
}

#[test]
fn client_profile_claude_headers_require_exact_provider_or_opt_in() {
    let request = std::collections::BTreeMap::from([
        ("x-app".into(), "cli".into()),
        ("user-agent".into(), "claude-cli/1.0".into()),
        ("anthropic-beta".into(), "claude-code-20250219".into()),
        ("x-claude-code-session-id".into(), "session".into()),
    ]);
    for (provider, adapter, explicit, expected) in [
        ("claude-code", "claude-code", false, true),
        ("claude-code-copy", "claude-code-copy", false, false),
        ("other", "claude-code", false, false),
        ("apikeyfan3", "apikeyfan3", false, false),
        ("apikeyfan3", "apikeyfan3", true, true),
    ] {
        let mut headers = vec![];
        propagate_provider_target_headers_with_profile(
            &mut headers,
            provider,
            adapter,
            &request,
            &openproxy_types::OpenAIRequest::default(),
            None,
            explicit.then_some(openproxy_types::ClientProfile::ClaudeCode),
        );
        for key in [
            "x-app",
            "anthropic-beta",
            "x-claude-code-session-id",
            "user-agent",
        ] {
            assert_eq!(
                headers.iter().any(|(k, _)| k.eq_ignore_ascii_case(key)),
                expected,
                "{provider} {key}"
            );
        }
    }
}
