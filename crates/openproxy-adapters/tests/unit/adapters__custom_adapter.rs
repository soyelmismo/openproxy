use super::*;
use crate::adapters::AdapterFormat;
use openproxy_types::{ModelId, ProviderId};

#[test]
fn test_build_chat_url() {
    let adapter = CustomAdapter::from_config(ProviderAdapterConfig {
        predictive_rate_limit_enabled: true,
        id: ProviderId::new("test"),
        name: "Test".to_string(),
        base_url: "https://api.test.com/v1".to_string(),
        auth_type: AdapterAuthType::Bearer,
        format: AdapterFormat::Mixed,
        extra_headers: vec![],
        anonymous_fallback: false,
        rate_limit_scope: "account".into(),
        allow_loopback: false,
    });

    let model = ModelId::new("model-a");
    assert_eq!(
        adapter.build_chat_url(TargetFormat::Openai, &model),
        "https://api.test.com/v1/chat/completions"
    );
    assert_eq!(
        adapter.build_chat_url(TargetFormat::Anthropic, &model),
        "https://api.test.com/v1/messages"
    );
    assert_eq!(
        adapter.build_chat_url(TargetFormat::Gemini, &model),
        "https://api.test.com/v1/chat/completions"
    );
    assert_eq!(
        adapter.build_chat_url(TargetFormat::Responses, &model),
        "https://api.test.com/v1/responses"
    );
}

#[test]
fn test_custom_adapter_metadata_deletable() {
    let adapter = CustomAdapter::from_config(ProviderAdapterConfig {
        predictive_rate_limit_enabled: true,
        id: ProviderId::new("custom-provider"),
        name: "Custom Provider".to_string(),
        base_url: "https://api.custom.com/v1".to_string(),
        auth_type: AdapterAuthType::Bearer,
        format: AdapterFormat::Openai,
        extra_headers: vec![],
        anonymous_fallback: false,
        rate_limit_scope: "account".into(),
        allow_loopback: false,
    });

    let meta = adapter.metadata();
    assert!(!meta.built_in, "custom adapter must not be built-in");
    assert!(meta.deletable, "custom adapter must be deletable");
}

#[test]
fn test_parse_custom_openai_models_valid() {
    let json = serde_json::json!({
        "data": [
            { "id": "gpt-4o" },
            { "id": "claude-3-5-sonnet" }
        ]
    });
    let models = parse_custom_openai_models(&json, TargetFormat::Openai).unwrap();
    assert_eq!(models.len(), 2);
    assert_eq!(models[0].model_id.as_str(), "gpt-4o");
    assert_eq!(models[1].model_id.as_str(), "claude-3-5-sonnet");
}

#[test]
fn test_parse_custom_openai_models_error_or_empty() {
    let error_json = serde_json::json!({
        "success": false,
        "error": {
            "message": "Internal error",
            "code": "INTERNAL_ERROR"
        }
    });
    assert!(parse_custom_openai_models(&error_json, TargetFormat::Openai).is_none());

    let empty_json = serde_json::json!({ "data": [] });
    let models = parse_custom_openai_models(&empty_json, TargetFormat::Openai).unwrap();
    assert!(models.is_empty());
}

#[test]
fn test_parse_custom_gemini_models() {
    let json = serde_json::json!({
        "models": [
            {
                "name": "models/gemini-1.5-pro",
                "displayName": "Gemini 1.5 Pro"
            },
            {
                "name": "gemini-1.5-flash"
            }
        ]
    });

    let models = parse_custom_gemini_models(&json).expect("should parse gemini models");
    assert_eq!(models.len(), 2);
    assert_eq!(models[0].model_id.as_str(), "gemini-1.5-pro");
    assert_eq!(models[0].display_name.as_deref(), Some("Gemini 1.5 Pro"));
    assert_eq!(models[0].target_format, TargetFormat::Gemini);

    assert_eq!(models[1].model_id.as_str(), "gemini-1.5-flash");
    assert_eq!(models[1].display_name.as_deref(), Some("gemini-1.5-flash"));
    assert_eq!(models[1].target_format, TargetFormat::Gemini);

    let invalid_json = serde_json::json!({ "data": [] });
    assert!(parse_custom_gemini_models(&invalid_json).is_none());
}

#[test]
fn test_build_custom_headers() {
    let bearer_buf = crate::upstream::format_bearer("secret-key");
    let extra = vec![
        ("Custom-Header".to_string(), "val1".to_string()),
        ("X-OpenProxy-Internal".to_string(), "ignore".to_string()),
    ];

    // 1. Bearer auth
    let h_bearer = build_custom_headers(AdapterAuthType::Bearer, "secret-key", &bearer_buf, &extra);
    assert_eq!(
        h_bearer,
        vec![
            ("Authorization", "Bearer secret-key"),
            ("Custom-Header", "val1")
        ]
    );

    // 2. XApiKey auth
    let h_xapi = build_custom_headers(AdapterAuthType::XApiKey, "secret-key", &bearer_buf, &extra);
    assert_eq!(
        h_xapi,
        vec![("x-api-key", "secret-key"), ("Custom-Header", "val1")]
    );

    // 3. GoogApiKey auth
    let h_goog = build_custom_headers(
        AdapterAuthType::GoogApiKey,
        "secret-key",
        &bearer_buf,
        &extra,
    );
    assert_eq!(
        h_goog,
        vec![("x-goog-api-key", "secret-key"), ("Custom-Header", "val1")]
    );

    // 4. Empty API key produces no auth header
    let h_empty = build_custom_headers(AdapterAuthType::Bearer, "", &bearer_buf, &extra);
    assert_eq!(h_empty, vec![("Custom-Header", "val1")]);
}

#[test]
fn custom_adapter_claude_code_profile_appends_beta_query_without_breaking_path() {
    use crate::adapters::apply_client_profile_url;
    use openproxy_types::ClientProfile;

    let adapter = CustomAdapter::from_config(ProviderAdapterConfig {
        predictive_rate_limit_enabled: true,
        id: openproxy_types::ProviderId::new("apikeyfan3"),
        name: "apikeyfan-ant50".to_string(),
        base_url: "https://api.apikey.fan".to_string(),
        auth_type: AdapterAuthType::Bearer,
        format: AdapterFormat::Anthropic,
        extra_headers: vec![],
        anonymous_fallback: false,
        rate_limit_scope: "account".into(),
        allow_loopback: false,
    });

    let base = adapter.build_chat_url(
        TargetFormat::Anthropic,
        &openproxy_types::ModelId::new("claude-opus-5-5"),
    );
    assert_eq!(base, "https://api.apikey.fan/messages");

    // With ClientProfile::ClaudeCode on Anthropic -> appends ?beta=true
    let with_profile = apply_client_profile_url(
        base.clone(),
        TargetFormat::Anthropic,
        Some(ClientProfile::ClaudeCode),
    );
    assert_eq!(with_profile, "https://api.apikey.fan/messages?beta=true");

    // Idempotent: never duplicates beta=
    let dedup = apply_client_profile_url(
        with_profile,
        TargetFormat::Anthropic,
        Some(ClientProfile::ClaudeCode),
    );
    assert_eq!(dedup, "https://api.apikey.fan/messages?beta=true");

    // Preserves existing query params using &beta=true
    let with_existing_q = apply_client_profile_url(
        "https://api.apikey.fan/messages?foo=bar".to_string(),
        TargetFormat::Anthropic,
        Some(ClientProfile::ClaudeCode),
    );
    assert_eq!(
        with_existing_q,
        "https://api.apikey.fan/messages?foo=bar&beta=true"
    );

    // Without client_profile (None) -> unchanged
    let without_profile = apply_client_profile_url(base, TargetFormat::Anthropic, None);
    assert_eq!(without_profile, "https://api.apikey.fan/messages");

    // Non-Anthropic target format -> unchanged
    let openai_url = apply_client_profile_url(
        "https://api.example.com/v1/chat/completions".to_string(),
        TargetFormat::Openai,
        Some(ClientProfile::ClaudeCode),
    );
    assert_eq!(openai_url, "https://api.example.com/v1/chat/completions");
}

#[test]
fn claude_code_profile_preserves_advanced_tool_use_and_oauth_betas() {
    let profile = crate::spoofer::claude_code_profile::ClaudeCodeProfile::default();
    let body = serde_json::json!({
        "model": "claude-opus-5-5",
        "messages": [{"role": "user", "content": "hi"}],
        "thinking": {"type": "adaptive", "display": "updates"},
        "output_config": {"effort": "high"}
    });
    let betas =
        crate::adapters::claude_code::cloaking::build_claude_code_betas_for_body_from_profile(
            "claude-opus-5-5",
            &body,
            true,
            &profile,
        );
    let list: Vec<&str> = betas.split(',').collect();
    assert!(
        list.contains(&"advanced-tool-use-2025-11-20"),
        "expected advanced-tool-use-2025-11-20 in {betas}"
    );
    assert!(
        list.contains(&"oauth-2025-04-20"),
        "expected oauth-2025-04-20 in {betas}"
    );
}

#[test]
fn claude_code_cloaking_skips_thinking_when_tool_choice_is_forced() {
    let profile = crate::spoofer::claude_code_profile::ClaudeCodeProfile::default();
    for kind in ["any", "tool"] {
        let mut body = serde_json::json!({
            "model": "claude-opus-5-5",
            "messages": [{"role": "user", "content": "call a tool"}],
            "tool_choice": {"type": kind}
        });
        crate::adapters::claude_code::cloaking::cloak_claude_request_body_from_profile(
            &mut body,
            "claude-opus-5-5",
            "acc-1",
            "sess-1",
            "dev-1",
            &profile,
        );
        assert!(
            body.get("thinking").is_none(),
            "thinking must NOT be injected when tool_choice.type == {kind}"
        );
    }

    let mut auto_body = serde_json::json!({
        "model": "claude-opus-5-5",
        "messages": [{"role": "user", "content": "hello"}],
        "tool_choice": {"type": "auto"}
    });
    crate::adapters::claude_code::cloaking::cloak_claude_request_body_from_profile(
        &mut auto_body,
        "claude-opus-5-5",
        "acc-1",
        "sess-1",
        "dev-1",
        &profile,
    );
    assert_eq!(auto_body["thinking"]["type"], "adaptive");
}

#[test]
fn custom_adapter_gemini_format_serializes_contents_and_url() {
    let adapter = CustomAdapter::from_config(ProviderAdapterConfig {
        predictive_rate_limit_enabled: true,
        id: ProviderId::new("apikeyfan4"),
        name: "apikeyfan_gemini".to_string(),
        base_url: "https://api.apikey.fan/v1beta/".to_string(),
        auth_type: AdapterAuthType::Bearer,
        format: AdapterFormat::Gemini,
        extra_headers: vec![],
        anonymous_fallback: false,
        rate_limit_scope: "account".into(),
        allow_loopback: false,
    });

    let model = ModelId::new("gemini-4-hydrogen");
    assert_eq!(
        adapter.build_chat_url(TargetFormat::Gemini, &model),
        "https://api.apikey.fan/v1beta/models/gemini-4-hydrogen:streamGenerateContent?alt=sse"
    );

    let req: openproxy_types::OpenAIRequest = serde_json::from_value(serde_json::json!({
        "model": "gemini-4-hydrogen",
        "messages": [{"role": "user", "content": "Hello Gemini"}],
        "max_tokens": 16
    }))
    .unwrap();
    let bytes = adapter
        .format_request(TargetFormat::Gemini, &req, &model, &req.messages, true)
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert!(
        body.get("contents")
            .and_then(|v| v.as_array())
            .is_some_and(|a| !a.is_empty()),
        "expected Gemini contents array, got {body}"
    );
    assert!(
        body.get("messages").is_none(),
        "must not emit OpenAI messages field for TargetFormat::Gemini: {body}"
    );
    assert_eq!(body["contents"][0]["parts"][0]["text"], "Hello Gemini");
}
