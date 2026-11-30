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
