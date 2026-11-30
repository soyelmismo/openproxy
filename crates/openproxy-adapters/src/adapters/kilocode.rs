use super::{
    AdapterAuthType, AdapterFormat, ModelId, ProviderAdapter, ProviderAdapterConfig, ProviderId,
    TargetFormat, UpstreamRequest,
};
pub use crate::spoofer::KILOCODE_SPOOFING_HEADERS;
use crate::spoofer::{ClientSpoofer, KilocodeSpoofer};

pub fn apply_kilocode_spoofing_headers(req: &mut UpstreamRequest) {
    KilocodeSpoofer.apply_to_request(req);
}

/// Adapter for <https://api.kilo.ai/api/openrouter>.
///
/// Kilocode is an OpenRouter gateway with its own auth. Chat goes through
/// `/v1/chat/completions` but models are listed at `/models` (not
/// `/v1/models`), so [`models_url`] overrides the default.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct KilocodeAdapter {
    config: ProviderAdapterConfig,
}

impl KilocodeAdapter {
    pub fn new() -> Self {
        Self {
            config: ProviderAdapterConfig {
                id: ProviderId::new("kilocode"),
                name: "Kilocode".into(),
                anonymous_fallback: false,
                rate_limit_scope: "account".into(),
                allow_loopback: false,
                predictive_rate_limit_enabled: true,
                base_url: "https://api.kilo.ai/api/openrouter/v1".into(),
                auth_type: AdapterAuthType::Bearer,
                format: AdapterFormat::Openai,
                extra_headers: vec![],
            },
        }
    }
}

crate::adapters::derive_default_from_new!(KilocodeAdapter);

impl ProviderAdapter for KilocodeAdapter {
    crate::adapters::impl_adapter_config!();

    fn models_url(&self) -> Option<String> {
        Some("https://api.kilo.ai/api/openrouter/models".into())
    }

    fn models_dev_canonical_ids(&self) -> &'static [&'static str] {
        &["kilocode"]
    }

    fn build_headers(
        &self,
        access_token: &str,
        _target_format: TargetFormat,
        _model: &ModelId,
    ) -> Vec<(String, String)> {
        super::build_spoofer_headers(
            self.build_auth_header(access_token),
            &KilocodeSpoofer,
            &self.config.extra_headers,
        )
    }

    fn metadata(&self) -> openproxy_types::ProviderMetadata {
        let mut meta = openproxy_types::ProviderMetadata::custom_default();
        meta.built_in = true;
        meta.deletable = false;
        meta.supports_quota = false;
        meta.quota_refresh_supported = false;
        meta
    }
}

#[cfg(test)]
#[path = "../../tests/unit/adapters__kilocode.rs"]
mod tests;
