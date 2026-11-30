use super::{
    AdapterAuthType, AdapterFormat, Arc, DiscoveredModel, ProviderAdapter, ProviderAdapterConfig,
    ProviderId, Result, UpstreamClient,
};

/// Adapter for TypeSafe AI (<https://api.typesafe.ai/v1>).
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct TypeSafeAdapter {
    config: ProviderAdapterConfig,
}

impl TypeSafeAdapter {
    pub fn new() -> Self {
        Self {
            config: ProviderAdapterConfig {
                id: ProviderId::new("typesafe"),
                name: "TypeSafe AI".into(),
                anonymous_fallback: false,
                rate_limit_scope: "account".into(),
                allow_loopback: false,
                predictive_rate_limit_enabled: true,
                base_url: "https://api.typesafe.ai/v1".into(),
                auth_type: AdapterAuthType::Bearer,
                format: AdapterFormat::SystemOne,
                extra_headers: vec![],
            },
        }
    }
}

crate::adapters::derive_default_from_new!(TypeSafeAdapter);

impl ProviderAdapter for TypeSafeAdapter {
    crate::adapters::impl_adapter_config!();

    fn fetch_models(
        &self,
        _upstream_client: &Arc<UpstreamClient>,
        _api_key: &str,
    ) -> impl std::future::Future<Output = Result<Vec<DiscoveredModel>>> + Send {
        use super::laya::system_one_decision_model;
        std::future::ready(Ok(vec![
            system_one_decision_model(
                "jev-latest",
                "TypeSafe Jev (Latest)",
                "typesafe",
                8_192,
                1_024,
            ),
            system_one_decision_model(
                "jev-1.13.0",
                "TypeSafe Jev 1.13.0",
                "typesafe",
                8_192,
                1_024,
            ),
        ]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_typesafe_adapter_config() {
        let adapter = TypeSafeAdapter::new();
        assert_eq!(adapter.id().as_str(), "typesafe");
        assert_eq!(adapter.format(), AdapterFormat::SystemOne);
        assert_eq!(
            adapter.build_system_one_url(),
            "https://api.typesafe.ai/v1/systemone"
        );
    }
}
