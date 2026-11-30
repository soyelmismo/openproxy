use super::*;
use crate::adapters::{AdapterAuthType, AdapterFormat};

#[test]
fn test_adapter_factory_create_builtin() {
    let factory = AdapterFactory::new();
    let gemini = factory.create_builtin(&ProviderId::new("gemini"));
    assert!(gemini.is_some());
    assert_eq!(gemini.unwrap().id().as_str(), "gemini");

    let nonexistent = factory.create_builtin(&ProviderId::new("nonexistent"));
    assert!(nonexistent.is_none());

    for builtin in factory.create_all() {
        let created = factory.create_builtin(builtin.id());
        assert!(created.is_some(), "missing builtin for {}", builtin.id());
        assert_eq!(created.unwrap().id(), builtin.id());
    }
}

#[test]
fn test_adapter_factory_create_from_config() {
    let factory = AdapterFactory::new();
    let config = ProviderAdapterConfig {
        predictive_rate_limit_enabled: true,
        id: ProviderId::new("custom-provider"),
        name: "Custom".to_string(),
        base_url: "https://api.custom.com/v1".into(),
        auth_type: AdapterAuthType::Bearer,
        format: AdapterFormat::Openai,
        extra_headers: vec![],
        anonymous_fallback: false,
        rate_limit_scope: "account".into(),
        allow_loopback: false,
    };
    let adapter = factory.create_from_config(config);
    assert_eq!(adapter.id().as_str(), "custom-provider");
}
