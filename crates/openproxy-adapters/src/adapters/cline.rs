use super::{
    AdapterAuthType, AdapterFormat, Arc, DiscoveredModel, ModelId, ProviderAdapter,
    ProviderAdapterConfig, ProviderId, Result, TargetFormat, UpstreamClient, UpstreamRequest,
    upstream_get_json,
};
pub use crate::spoofer::CLINE_SPOOFING_HEADERS;
use crate::spoofer::{ClientSpoofer, ClineSpoofer};
use openproxy_types::ResultExt;

pub fn apply_cline_spoofing_headers(req: &mut UpstreamRequest) {
    ClineSpoofer.apply_to_request(req);
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ClineAdapter {
    config: ProviderAdapterConfig,
}

#[derive(serde::Deserialize, Debug)]
struct ClineRecommendedModels {
    #[serde(default)]
    recommended: Vec<ClineModelEntry>,
    #[serde(default)]
    free: Vec<ClineModelEntry>,
    #[serde(default)]
    #[serde(rename = "clinePass")]
    cline_pass: Vec<ClineModelEntry>,
}

#[derive(serde::Deserialize, Debug)]
struct ClineModelEntry {
    id: String,
    #[serde(default)]
    name: String,
}

impl ClineAdapter {
    pub fn new() -> Self {
        Self {
            config: ProviderAdapterConfig {
                id: ProviderId::new("cline"),
                name: "Cline".into(),
                anonymous_fallback: false,
                rate_limit_scope: "account".into(),
                allow_loopback: false,
                predictive_rate_limit_enabled: true,
                base_url: "https://api.cline.bot/api/v1".into(),
                auth_type: AdapterAuthType::OAuth,
                format: AdapterFormat::Openai,
                extra_headers: vec![],
            },
        }
    }
}

crate::adapters::derive_default_from_new!(ClineAdapter);

fn make_cline_model_id(mut id: String, is_free: bool) -> String {
    if is_free && !id.ends_with(":free") && !id.contains("-free") {
        id.push_str(":free");
    }
    id
}

fn map_cline_entry(entry: ClineModelEntry, is_free: bool) -> DiscoveredModel {
    let id = make_cline_model_id(entry.id, is_free);
    let caps = openproxy_types::ModelCapabilities {
        vision: Some(true),
        tool_calling: Some(true),
        reasoning: Some(true),
        thinking: Some(true),
        ..Default::default()
    };
    DiscoveredModel {
        model_id: ModelId::new(id),
        display_name: Some(entry.name),
        target_format: TargetFormat::Openai,
        context_length: Some(128_000),
        max_output_tokens: Some(8_192),
        input_modalities: None,
        output_modalities: None,
        model_type: Some("chat".to_string()),
        family: None,
        capabilities: Some(caps),
    }
}

impl ProviderAdapter for ClineAdapter {
    crate::adapters::impl_adapter_config!();

    fn build_headers(
        &self,
        access_token: &str,
        _target_format: TargetFormat,
        _model: &ModelId,
    ) -> Vec<(String, String)> {
        super::build_spoofer_headers(
            self.build_auth_header(access_token),
            &ClineSpoofer,
            &self.config.extra_headers,
        )
    }

    fn metadata(&self) -> openproxy_types::ProviderMetadata {
        let mut meta = openproxy_types::ProviderMetadata::custom_default();
        meta.built_in = true;
        meta.deletable = false;
        meta.supports_quota = false;
        meta.quota_refresh_supported = false;
        meta.requires_oauth = true;
        meta.oauth_refresh_lead_seconds = Some(300);
        meta
    }

    fn build_auth_header(&self, access_token: &str) -> Option<(String, String)> {
        let token = if access_token.starts_with("workos:") {
            access_token.to_string()
        } else {
            format!("workos:{access_token}")
        };
        Some(crate::upstream::bearer_auth_header(&token))
    }

    fn models_url(&self) -> Option<String> {
        Some("https://api.cline.bot/api/v1/ai/cline/recommended-models".into())
    }

    async fn fetch_models(
        &self,
        upstream_client: &Arc<UpstreamClient>,
        _api_key: &str,
    ) -> Result<Vec<DiscoveredModel>> {
        let url = self.models_url().ok_or_else(|| {
            openproxy_types::error::CoreError::Internal("missing models_url".into())
        })?;

        let body = upstream_get_json(upstream_client, &url, &[], self.config().allow_loopback)
            .await
            .map_err(openproxy_types::error::CoreError::UpstreamConnection)?;

        let payload: ClineRecommendedModels =
            serde_json::from_value(body).ctx_parse("cline parse error")?;

        let discovered = payload
            .recommended
            .into_iter()
            .map(|e| map_cline_entry(e, false))
            .chain(payload.free.into_iter().map(|e| map_cline_entry(e, true)))
            .chain(
                payload
                    .cline_pass
                    .into_iter()
                    .map(|e| map_cline_entry(e, false)),
            )
            .collect();

        Ok(discovered)
    }

    fn wrap_request_body(
        &self,
        body: bytes::Bytes,
        _target_format: TargetFormat,
        _model: &ModelId,
        _resolved_target: &openproxy_types::context::ResolvedTarget,
    ) -> std::result::Result<bytes::Bytes, openproxy_types::error::CoreError> {
        crate::adapters::traits::patch_json_request_body(body, patch_cline_request_object)
    }
}

fn normalize_cline_model_name(model_str: &mut String) {
    if let Some(stripped) = model_str
        .strip_suffix(":free")
        .or_else(|| model_str.strip_suffix("-free"))
    {
        *model_str = stripped.to_string();
    }
}

fn patch_cline_request_object(obj: &mut serde_json::Map<String, serde_json::Value>) {
    if let Some(serde_json::Value::String(model_str)) = obj.get_mut("model") {
        normalize_cline_model_name(model_str);
    }
    // Cline backend ALWAYS requires stream: true, else it returns HTTP 500 "empty response content"
    if obj.get("stream").is_none_or(serde_json::Value::is_boolean) {
        obj.insert("stream".to_string(), serde_json::Value::Bool(true));
    }
}

#[cfg(test)]
#[path = "../../tests/unit/adapters__cline.rs"]
mod tests;
