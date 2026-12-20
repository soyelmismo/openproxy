use super::*;

#[test]
fn allowed_providers_blocks_cross_provider_prefixed_model() {
    let key = ApiKey {
        id: openproxy_types::ids::ApiKeyId(1),
        key_hash: "0".repeat(64),
        key_prefix: Some("op_test".into()),
        label: Some("openai-only".into()),
        scopes: vec!["chat".into()],
        allowed_providers: Some(vec!["openai".into()]),
        blacklisted_providers: None,
        allowed_models: None,
        blacklisted_models: None,
        allowed_combos: None,
        only_whitelisted: false,
        zdr: false,

        payg_overflow_enabled: false,
        is_active: true,
        revoked_at: None,
        created_at: "2026-01-01T00:00:00Z".into(),
        expires_at: None,
        last_used_at: None,
        created_by: None,
    };

    assert!(
        !key.is_model_allowed("openai/gpt-4o", Some("openrouter")),
        "aggregator provider 'openrouter' must not bypass allowed_providers=['openai'] via model prefix"
    );
    assert!(key.is_model_allowed("gpt-4o", Some("openai")));
}
