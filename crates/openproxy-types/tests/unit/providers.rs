use super::*;

#[test]
fn test_provider_format_as_str() {
    assert_eq!(ProviderFormat::Openai.as_str(), "openai");
    assert_eq!(ProviderFormat::Anthropic.as_str(), "anthropic");
    assert_eq!(ProviderFormat::Mixed.as_str(), "mixed");
    assert_eq!(ProviderFormat::Gemini.as_str(), "gemini");
    assert_eq!(ProviderFormat::Responses.as_str(), "responses");
    assert_eq!(ProviderFormat::Atomesus.as_str(), "atomesus");
    assert_eq!(ProviderFormat::CommandCodeGo.as_str(), "commandcodego");
}

#[test]
fn test_provider_format_parse() {
    assert_eq!(
        ProviderFormat::parse("openai").unwrap(),
        ProviderFormat::Openai
    );
    assert_eq!(
        ProviderFormat::parse("anthropic").unwrap(),
        ProviderFormat::Anthropic
    );
    assert_eq!(
        ProviderFormat::parse("mixed").unwrap(),
        ProviderFormat::Mixed
    );
    assert_eq!(
        ProviderFormat::parse("gemini").unwrap(),
        ProviderFormat::Gemini
    );
    assert_eq!(
        ProviderFormat::parse("responses").unwrap(),
        ProviderFormat::Responses
    );
    assert_eq!(
        ProviderFormat::parse("atomesus").unwrap(),
        ProviderFormat::Atomesus
    );
    assert_eq!(
        ProviderFormat::parse("commandcodego").unwrap(),
        ProviderFormat::CommandCodeGo
    );

    assert!(ProviderFormat::parse("invalid").is_err());
    assert_eq!(
        ProviderFormat::parse("invalid").unwrap_err(),
        "invalid provider format: invalid"
    );
}

#[test]
fn test_provider_format_default_target_format() {
    assert_eq!(
        ProviderFormat::Openai.default_target_format(),
        TargetFormat::Openai
    );
    assert_eq!(
        ProviderFormat::Anthropic.default_target_format(),
        TargetFormat::Anthropic
    );
    assert_eq!(
        ProviderFormat::Gemini.default_target_format(),
        TargetFormat::Gemini
    );
    assert_eq!(
        ProviderFormat::Responses.default_target_format(),
        TargetFormat::Responses
    );
    assert_eq!(
        ProviderFormat::Atomesus.default_target_format(),
        TargetFormat::Atomesus
    );
    assert_eq!(
        ProviderFormat::CommandCodeGo.default_target_format(),
        TargetFormat::CommandCodeGo
    );
    assert_eq!(
        ProviderFormat::Mixed.default_target_format(),
        TargetFormat::Openai
    );
}

#[test]
fn test_auth_type_as_str() {
    assert_eq!(AuthType::Bearer.as_str(), "bearer");
    assert_eq!(AuthType::XApiKey.as_str(), "x-api-key");
    assert_eq!(AuthType::GoogApiKey.as_str(), "goog-api-key");
    assert_eq!(AuthType::OAuth.as_str(), "oauth");
    assert_eq!(AuthType::None.as_str(), "none");
}

#[test]
fn test_rate_limit_scope_parse() {
    assert_eq!(
        RateLimitScope::parse("account").unwrap(),
        RateLimitScope::Account
    );
    assert_eq!(
        RateLimitScope::parse("model").unwrap(),
        RateLimitScope::Model
    );
    assert!(RateLimitScope::parse("invalid").is_err());
}

#[test]
fn test_rate_limit_scope_as_str() {
    assert_eq!(RateLimitScope::Account.as_str(), "account");
    assert_eq!(RateLimitScope::Model.as_str(), "model");
}

#[test]
fn test_auth_type_parse() {
    assert_eq!(AuthType::parse("bearer").unwrap(), AuthType::Bearer);
    assert_eq!(AuthType::parse("x-api-key").unwrap(), AuthType::XApiKey);
    assert_eq!(
        AuthType::parse("goog-api-key").unwrap(),
        AuthType::GoogApiKey
    );
    assert_eq!(AuthType::parse("oauth").unwrap(), AuthType::OAuth);
    assert_eq!(AuthType::parse("none").unwrap(), AuthType::None);

    assert!(AuthType::parse("invalid").is_err());
    assert_eq!(
        AuthType::parse("invalid").unwrap_err(),
        "invalid auth_type: invalid"
    );
}

#[test]
fn test_provider_struct_has_favicon_zero_heap_overhead() {
    let json_with_fav = r#"{
        "id": "prov1",
        "name": "Provider 1",
        "base_url": "https://p1.example.com",
        "auth_type": "bearer",
        "format": "openai",
        "active": true,
        "created_at": "2026-01-01T00:00:00Z",
        "rate_limit_scope": "account",
        "has_favicon": true
    }"#;

    let p: Provider = serde_json::from_str(json_with_fav).expect("deserialize with has_favicon");
    assert!(p.has_favicon);

    // Verify legacy JSON containing favicon_base64 is accepted but ignored, defaulting has_favicon to false
    let legacy_json = r#"{
        "id": "prov2",
        "name": "Provider 2",
        "base_url": "https://p2.example.com",
        "auth_type": "bearer",
        "format": "openai",
        "created_at": "2026-01-01T00:00:00Z",
        "rate_limit_scope": "account",
        "favicon_base64": "data:image/x-icon;base64,AAABAAEAICAAAAAAAACoCAAAFgAAACgAAAAg..."
    }"#;

    let p2: Provider = serde_json::from_str(legacy_json).expect("deserialize legacy json");
    assert!(!p2.has_favicon);

    assert_eq!(std::mem::size_of_val(&p.has_favicon), 1);

    let serialized = serde_json::to_string(&p).expect("serialize provider");
    assert!(serialized.contains(r#""has_favicon":true"#));
    assert!(!serialized.contains("favicon_base64"));
}

#[test]
fn test_formats_metadata_and_descriptors() {
    let meta = FormatsMetadata::current();
    assert_eq!(meta.target_formats.len(), TargetFormat::ALL.len());
    assert_eq!(meta.provider_formats.len(), ProviderFormat::ALL.len());

    let openai_tf = meta
        .target_formats
        .iter()
        .find(|d| d.id == TargetFormat::Openai)
        .expect("openai target format");
    assert_eq!(openai_tf.endpoint.as_deref(), Some("/v1/chat/completions"));

    let responses_tf = meta
        .target_formats
        .iter()
        .find(|d| d.id == TargetFormat::Responses)
        .expect("responses target format");
    assert_eq!(responses_tf.endpoint.as_deref(), Some("/v1/responses"));

    let mixed_pf = meta
        .provider_formats
        .iter()
        .find(|d| d.id == ProviderFormat::Mixed)
        .expect("mixed provider format");
    assert_eq!(mixed_pf.default_target_format, TargetFormat::Openai);
}

#[test]
fn test_provider_metadata_custom_default_and_serde() {
    let meta = ProviderMetadata::custom_default();
    assert!(!meta.built_in);
    assert!(meta.deletable);
    assert!(!meta.supports_quota);
    assert!(!meta.quota_refresh_supported);
    assert!(!meta.requires_oauth);
    assert_eq!(meta.oauth_refresh_lead_seconds, None);

    let json_str = serde_json::to_string(&meta).expect("serialize ProviderMetadata");
    let deserialized: ProviderMetadata =
        serde_json::from_str(&json_str).expect("deserialize ProviderMetadata");

    assert_eq!(deserialized.built_in, meta.built_in);
    assert_eq!(deserialized.deletable, meta.deletable);
    assert_eq!(deserialized.supports_quota, meta.supports_quota);
    assert_eq!(
        deserialized.quota_refresh_supported,
        meta.quota_refresh_supported
    );
    assert_eq!(deserialized.requires_oauth, meta.requires_oauth);
    assert_eq!(
        deserialized.oauth_refresh_lead_seconds,
        meta.oauth_refresh_lead_seconds
    );
}
