use super::*;
use openproxy_types::OpenAIMessage;

#[test]
fn test_derive_conversation_affinity_multi_turn_stability() {
    let req_turn1 = OpenAIRequest {
        messages: vec![OpenAIMessage {
            role: "user".into(),
            content: Some(serde_json::json!("Root prompt question")),
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extra: Default::default(),
        }],
        ..Default::default()
    };

    let h1 = derive_conversation_affinity(&req_turn1);
    assert!(h1.starts_with("sess-openproxy-"));

    let mut req_turn2 = req_turn1;
    req_turn2.messages.push(OpenAIMessage {
        role: "assistant".into(),
        content: Some(serde_json::json!("Assistant reply")),
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extra: Default::default(),
    });
    req_turn2.messages.push(OpenAIMessage {
        role: "user".into(),
        content: Some(serde_json::json!("Second question")),
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extra: Default::default(),
    });

    let h2 = derive_conversation_affinity(&req_turn2);
    assert_eq!(h1, h2, "Affinity must remain invariant across turn 1 and 2");

    let mut req_turn3 = req_turn2.clone();
    req_turn3.messages.push(OpenAIMessage {
        role: "assistant".into(),
        content: Some(serde_json::json!("Assistant reply 2")),
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extra: Default::default(),
    });
    req_turn3.messages.push(OpenAIMessage {
        role: "user".into(),
        content: Some(serde_json::json!("Third question")),
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extra: Default::default(),
    });

    let h3 = derive_conversation_affinity(&req_turn3);
    assert_eq!(h1, h3, "Affinity must remain invariant across turn 1 and 3");
}

#[test]
fn test_derive_conversation_affinity_with_system_prompt() {
    let req1 = OpenAIRequest {
        messages: vec![
            OpenAIMessage {
                role: "system".into(),
                content: Some(serde_json::json!("System instruction")),
                name: None,
                tool_call_id: None,
                tool_calls: None,
                extra: Default::default(),
            },
            OpenAIMessage {
                role: "user".into(),
                content: Some(serde_json::json!("First user question")),
                name: None,
                tool_call_id: None,
                tool_calls: None,
                extra: Default::default(),
            },
        ],
        ..Default::default()
    };

    let mut req2 = req1.clone();
    req2.messages.push(OpenAIMessage {
        role: "assistant".into(),
        content: Some(serde_json::json!("Answer 1")),
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extra: Default::default(),
    });

    let h1 = derive_conversation_affinity(&req1);
    let h2 = derive_conversation_affinity(&req2);
    assert_eq!(h1, h2);
}

#[test]
fn test_resolve_canonical_session_priority() {
    let mut headers = BTreeMap::new();
    let mut req = OpenAIRequest::default();

    headers.insert("x-session-id".into(), "downstream-sess-1".into());
    req.user = Some("user-sess-2".into());
    req.extra
        .insert("session_id".into(), serde_json::json!("extra-sess-3"));
    assert_eq!(
        resolve_canonical_session(&headers, &req),
        "downstream-sess-1"
    );

    headers.clear();
    assert_eq!(resolve_canonical_session(&headers, &req), "user-sess-2");

    req.user = None;
    assert_eq!(resolve_canonical_session(&headers, &req), "extra-sess-3");

    req.extra.clear();
    req.messages = vec![OpenAIMessage {
        role: "user".into(),
        content: Some(serde_json::json!("Test prompt")),
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extra: Default::default(),
    }];
    let derived = resolve_canonical_session(&headers, &req);
    assert!(derived.starts_with("sess-openproxy-"));
}

fn find_header<'a>(list: &'a [(String, String)], key: &str) -> Option<&'a str> {
    list.iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.as_str())
}

#[test]
fn test_translators_apply_session() {
    let mut codex_hdrs = vec![];
    CodexSessionTranslator.apply_session(&mut codex_hdrs, "sess-test-123");
    assert_eq!(
        find_header(&codex_hdrs, "session-id"),
        Some("sess-test-123")
    );
    assert_eq!(
        find_header(&codex_hdrs, "x-session-id"),
        Some("sess-test-123")
    );
    assert_eq!(
        find_header(&codex_hdrs, "x-conversation-id"),
        Some("sess-test-123")
    );
    assert_eq!(
        find_header(&codex_hdrs, "x-codex-session"),
        Some("sess-test-123")
    );
    assert_eq!(
        find_header(&codex_hdrs, "x-session-affinity"),
        Some("sess-test-123")
    );

    let mut opencode_hdrs = vec![];
    OpenCodeSessionTranslator.apply_session(&mut opencode_hdrs, "sess-test-123");
    let opencode_sess = find_header(&opencode_hdrs, "x-opencode-session").unwrap();
    assert!(opencode_sess.starts_with("ses_"));

    let mut cb_hdrs = vec![];
    CodeBuddySessionTranslator.apply_session(&mut cb_hdrs, "sess-openproxy-12345");
    let cb_sess = find_header(&cb_hdrs, "x-conversation-id").unwrap();
    assert!(uuid::Uuid::parse_str(cb_sess).is_ok());

    let mut cmd_hdrs = vec![];
    CommandCodeSessionTranslator.apply_session(&mut cmd_hdrs, "sess-cmd-456");
    assert_eq!(find_header(&cmd_hdrs, "x-session-id"), Some("sess-cmd-456"));
    assert_eq!(
        find_header(&cmd_hdrs, "x-conversation-id"),
        Some("sess-cmd-456")
    );
    assert_eq!(
        find_header(&cmd_hdrs, "x-session-affinity"),
        Some("sess-cmd-456")
    );

    let mut minimax_hdrs = vec![];
    MiniMaxSessionTranslator.apply_session(&mut minimax_hdrs, "abc789");
    assert_eq!(
        find_header(&minimax_hdrs, "x-mavis-session-id"),
        Some("session_abc789")
    );

    let mut kiro_hdrs = vec![];
    KiroSessionTranslator.apply_session(&mut kiro_hdrs, "kiro-sess-1");
    assert_eq!(
        find_header(&kiro_hdrs, "x-conversation-id"),
        Some("kiro-sess-1")
    );

    let mut agy_hdrs = vec![];
    AntigravitySessionTranslator.apply_session(&mut agy_hdrs, "agy-sess-1");
    let agy_sess = find_header(&agy_hdrs, "x-vscode-sessionid").unwrap();
    assert!(uuid::Uuid::parse_str(agy_sess).is_ok());
    assert_eq!(
        find_header(&agy_hdrs, "x-session-affinity"),
        Some("agy-sess-1")
    );

    let mut def_hdrs = vec![];
    DefaultSessionTranslator.apply_session(&mut def_hdrs, "def-sess-1");
    assert_eq!(
        find_header(&def_hdrs, "x-session-affinity"),
        Some("def-sess-1")
    );
    assert_eq!(
        find_header(&def_hdrs, "x-conversation-id"),
        Some("def-sess-1")
    );
    assert_eq!(find_header(&def_hdrs, "session-id"), Some("def-sess-1"));
}

#[test]
fn test_apply_provider_session_affinity_dispatch() {
    let req_headers = BTreeMap::new();
    let openai_req = OpenAIRequest {
        messages: vec![OpenAIMessage {
            role: "user".into(),
            content: Some(serde_json::json!("Prompt for session dispatch")),
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extra: Default::default(),
        }],
        ..Default::default()
    };

    let mut agy_headers = vec![];
    apply_provider_session_affinity(
        &mut agy_headers,
        "antigravity",
        "antigravity",
        &req_headers,
        &openai_req,
    );
    assert!(find_header(&agy_headers, "x-vscode-sessionid").is_some());
    assert!(find_header(&agy_headers, "x-session-affinity").is_some());

    let mut cmd_headers = vec![];
    apply_provider_session_affinity(
        &mut cmd_headers,
        "commandcode",
        "commandcode",
        &req_headers,
        &openai_req,
    );
    assert!(find_header(&cmd_headers, "x-session-id").is_some());
    assert_eq!(
        find_header(&cmd_headers, "x-session-id"),
        find_header(&cmd_headers, "x-conversation-id")
    );
    assert_eq!(
        find_header(&cmd_headers, "x-session-id"),
        find_header(&cmd_headers, "x-session-affinity")
    );

    let mut claude_headers = vec![];
    apply_provider_session_affinity(
        &mut claude_headers,
        "claude-code",
        "claude-code",
        &req_headers,
        &openai_req,
    );
    let claude_sess = find_header(&claude_headers, "x-claude-code-session-id");
    assert!(claude_sess.is_some());
    assert!(uuid::Uuid::parse_str(claude_sess.unwrap()).is_ok());
}

#[test]
fn test_format_as_uuid_rfc4122() {
    let non_uuids = ["arbitrary-session-token", "sess-openproxy-12345", ""];
    for case in non_uuids {
        let res = openproxy_types::format_as_v4_uuid(case);
        let u = uuid::Uuid::parse_str(&res).expect("valid uuid");
        assert_eq!(u.get_variant(), uuid::Variant::RFC4122);
        assert_eq!(u.get_version(), Some(uuid::Version::Random));
    }

    let existing = "123e4567-e89b-12d3-a456-426614174000";
    let res = openproxy_types::format_as_v4_uuid(existing);
    assert_eq!(res, existing);
}
