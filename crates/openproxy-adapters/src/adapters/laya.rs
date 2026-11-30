use super::{
    AdapterAuthType, AdapterFormat, Arc, DiscoveredModel, ModelId, ProviderAdapter,
    ProviderAdapterConfig, ProviderId, Result, TargetFormat, UpstreamClient,
};

/// Adapter for local or self-hosted Laya (ModernBERT/mmBERT) System One models.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct LayaAdapter {
    config: ProviderAdapterConfig,
}

impl LayaAdapter {
    pub fn new() -> Self {
        Self {
            config: ProviderAdapterConfig {
                id: ProviderId::new("laya"),
                name: "Laya (Self-Hosted)".into(),
                anonymous_fallback: true,
                rate_limit_scope: "account".into(),
                allow_loopback: false,
                predictive_rate_limit_enabled: true,
                base_url: "http://localhost:8770/v1".into(),
                auth_type: AdapterAuthType::None,
                format: AdapterFormat::SystemOne,
                extra_headers: vec![],
            },
        }
    }
}

crate::adapters::derive_default_from_new!(LayaAdapter);

pub(crate) fn system_one_decision_model(
    id: &str,
    name: &str,
    family: &str,
    ctx: i64,
    out: i64,
) -> DiscoveredModel {
    DiscoveredModel {
        model_id: ModelId::new(id),
        display_name: Some(name.into()),
        target_format: TargetFormat::SystemOne,
        context_length: Some(ctx),
        max_output_tokens: Some(out),
        input_modalities: Some(vec!["text".into()].into()),
        output_modalities: Some(vec!["text".into()].into()),
        model_type: Some("decision".into()),
        family: Some(family.into()),
        capabilities: None,
    }
}

impl ProviderAdapter for LayaAdapter {
    crate::adapters::impl_adapter_config!();

    #[cfg(feature = "laya-engine")]
    fn local_system_one_executor(&self) -> Option<super::traits::LocalSystemOneExecutor> {
        super::laya_engine::is_enabled().then_some(super::laya_engine::execute_decision)
    }

    fn is_anonymous_fallback(&self) -> bool {
        true
    }

    fn fetch_models(
        &self,
        _upstream_client: &Arc<UpstreamClient>,
        _api_key: &str,
    ) -> impl std::future::Future<Output = Result<Vec<DiscoveredModel>>> + Send {
        std::future::ready(Ok(vec![
            system_one_decision_model("laya", "Convai Laya (ModernBERT)", "laya", 8_192, 1_024),
            system_one_decision_model(
                "laya-multilingual",
                "Convai Laya Multilingual (mmBERT)",
                "laya",
                8_192,
                1_024,
            ),
            system_one_decision_model(
                "laya-typed-decisions",
                "Convai Laya Typed Decisions",
                "laya",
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
    fn test_laya_adapter_config() {
        let adapter = LayaAdapter::new();
        assert_eq!(adapter.id().as_str(), "laya");
        assert!(adapter.is_anonymous_fallback());
        assert_eq!(adapter.format(), AdapterFormat::SystemOne);
        assert_eq!(
            adapter.build_system_one_url(),
            "http://localhost:8770/v1/systemone"
        );
    }

    #[tokio::test]
    async fn test_laya_fetch_models() {
        let adapter = LayaAdapter::new();
        let client = Arc::new(UpstreamClient::new());
        let models = adapter
            .fetch_models(&client, "")
            .await
            .expect("fetch_models should succeed");

        assert_eq!(models.len(), 3);
        assert_eq!(models[0].model_id.as_str(), "laya");
        assert_eq!(
            models[0].display_name.as_deref(),
            Some("Convai Laya (ModernBERT)")
        );
        assert_eq!(models[0].target_format, TargetFormat::SystemOne);
        assert_eq!(models[0].context_length, Some(8_192));
        assert_eq!(models[0].max_output_tokens, Some(1_024));

        assert_eq!(models[1].model_id.as_str(), "laya-multilingual");
        assert_eq!(models[2].model_id.as_str(), "laya-typed-decisions");
    }
}
