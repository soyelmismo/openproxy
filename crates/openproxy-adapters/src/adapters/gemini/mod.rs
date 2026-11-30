use super::{
    AdapterAuthType, AdapterFormat, Arc, CoreError, DiscoveredModel, ModelId,
    PreparedSystemOneRequest, ProviderAdapter, ProviderAdapterConfig, ProviderId, Result,
    TargetFormat, UpstreamClient, build_discovered_model_full, fetch_models_with_auth,
};
use openproxy_types::systemone::{SystemOneRequest, SystemOneResponse};

mod decisions;
pub mod embeddings;
pub mod media;
pub mod translate;
mod translate_response;
pub mod types;

#[cfg(test)]
#[path = "../../../tests/unit/adapters__gemini__tests/mod.rs"]
mod tests;

pub use embeddings::*;
pub use media::*;
pub use translate::*;
pub use translate_response::map_gemini_finish_reason;
pub use types::*;

/// Adapter for Google's Gemini API (`generativelanguage.googleapis.com`).
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct GeminiAdapter {
    config: ProviderAdapterConfig,
}

impl GeminiAdapter {
    pub fn new() -> Self {
        Self {
            config: ProviderAdapterConfig {
                id: ProviderId::new("gemini"),
                name: "Google Gemini".into(),
                anonymous_fallback: false,
                rate_limit_scope: "account".into(),
                allow_loopback: false,
                predictive_rate_limit_enabled: true,
                base_url: "https://generativelanguage.googleapis.com/v1beta".into(),
                auth_type: AdapterAuthType::GoogApiKey,
                format: AdapterFormat::Gemini,
                extra_headers: vec![],
            },
        }
    }
}

crate::adapters::derive_default_from_new!(GeminiAdapter);

impl ProviderAdapter for GeminiAdapter {
    crate::adapters::impl_adapter_config!();

    fn models_dev_canonical_ids(&self) -> &'static [&'static str] {
        &["google"]
    }

    fn build_chat_url(&self, _target_format: TargetFormat, model: &ModelId) -> String {
        let safe_model = crate::adapters::traits::sanitize_url_path_segment(model.as_str());
        format!(
            "{}/models/{safe_model}:streamGenerateContent?alt=sse",
            self.config.base_url
        )
    }

    fn models_url(&self) -> Option<String> {
        // Google defaults ListModels to 50 items per page; `gemini-decision-1`
        // sits behind the first page, so a pageless refresh silently drops it.
        // 1000 is the documented maximum and keeps discovery one-shot.
        Some(format!("{}/models?pageSize=1000", self.config.base_url))
    }

    /// Gemini's embeddings endpoint takes the model in the path, unlike OpenAI
    /// which puts it in the body.
    ///
    /// `batchEmbedContents` is used unconditionally, even for a single item, so
    /// there is exactly one request shape and one response shape. The response
    /// translator still understands the singular envelope.
    fn build_embeddings_url(&self, model: &ModelId) -> String {
        let safe_model = crate::adapters::traits::sanitize_url_path_segment(model.as_str());
        format!(
            "{}/models/{}:batchEmbedContents",
            self.config.base_url, safe_model
        )
    }

    fn format_embedding_request(
        &self,
        _target_format: TargetFormat,
        req: &openproxy_types::embeddings::EmbeddingRequest,
        upstream_model: &str,
    ) -> std::result::Result<bytes::Bytes, CoreError> {
        serialize_gemini_embedding_request(req, upstream_model)
    }

    fn translate_embedding_response(
        &self,
        response_body: serde_json::Value,
    ) -> std::result::Result<openproxy_types::embeddings::EmbeddingResponse, CoreError> {
        deserialize_gemini_embedding_response(response_body)
    }

    async fn fetch_models(
        &self,
        upstream_client: &Arc<UpstreamClient>,
        api_key: &str,
    ) -> Result<Vec<DiscoveredModel>> {
        let url = self
            .models_url()
            .ok_or_else(|| CoreError::Internal("gemini: models_url is None (impossible)".into()))?;

        fetch_models_with_auth(
            &url,
            upstream_client,
            &[("x-goog-api-key", api_key)],
            "models",
            "gemini",
            self.config().allow_loopback,
            |m| {
                let full_name = m.get("name").and_then(|v| v.as_str())?;
                let id = full_name.strip_prefix("models/").unwrap_or(full_name);
                let display_name = m
                    .get("displayName")
                    .and_then(|v| v.as_str())
                    .map(ToString::to_string);
                let ctx = m.get("inputTokenLimit").and_then(serde_json::Value::as_i64);
                let out = m
                    .get("outputTokenLimit")
                    .and_then(serde_json::Value::as_i64);
                let mut model = build_discovered_model_full(
                    id.to_string(),
                    display_name,
                    TargetFormat::Gemini,
                    ctx,
                    out,
                );
                // Decision-only models (e.g. `gemini-decision-1`) expose
                // `supportedGenerationMethods: ["createDecision"]` and reject
                // `generateContent`; tag them so routing/metering know.
                let methods: Vec<String> = m
                    .get("supportedGenerationMethods")
                    .and_then(serde_json::Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(serde_json::Value::as_str)
                            .map(ToString::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                if methods.iter().any(|s| s == "createDecision") {
                    model.model_type = Some("decision".into());
                    model.max_output_tokens = Some(0);
                }
                Some(model)
            },
        )
        .await
    }

    /// Google exposes the Decisions API at `POST {base}/decisions`
    /// (not `/systemone` like Jev/Laya backends).
    fn build_system_one_url(&self) -> String {
        format!("{}/decisions", self.config.base_url.trim_end_matches('/'))
    }

    fn prepare_system_one_request(
        &self,
        req: &SystemOneRequest,
        upstream_model: &str,
    ) -> Result<PreparedSystemOneRequest> {
        decisions::prepare(req, upstream_model)
    }

    fn format_request(
        &self,
        _target_format: TargetFormat,
        req: &openproxy_types::OpenAIRequest,
        model: &ModelId,
        messages: &[openproxy_types::OpenAIMessage],
        _stream: bool,
    ) -> std::result::Result<bytes::Bytes, CoreError> {
        serialize_gemini_request_with_model(req, messages, Some(model.as_str()))
    }

    fn wrap_request_body(
        &self,
        body: bytes::Bytes,
        _target_format: TargetFormat,
        model: &ModelId,
        resolved_target: &openproxy_types::context::ResolvedTarget,
    ) -> std::result::Result<bytes::Bytes, openproxy_types::error::CoreError> {
        let supports_thinking = gemini_model_supports_thinking(model.as_str());
        if !supports_thinking {
            if !body
                .windows(b"\"thinkingConfig\"".len())
                .any(|w| w == b"\"thinkingConfig\"")
            {
                return Ok(body);
            }
            return crate::adapters::traits::patch_json_request_body_if_changed(body, |obj| {
                obj.get_mut("generationConfig")
                    .and_then(|v| v.as_object_mut())
                    .is_some_and(|gen_cfg| gen_cfg.remove("thinkingConfig").is_some())
            });
        }
        if !body
            .windows(b"thought_signature".len())
            .any(|w| w == b"thought_signature")
            && !body
                .windows(b"functionCall".len())
                .any(|w| w == b"functionCall")
            && !body
                .windows(b"function_call".len())
                .any(|w| w == b"function_call")
        {
            return Ok(body);
        }
        let sig_scope = crate::adapters::thought_signature_cache::scope_for_target(resolved_target);
        crate::adapters::traits::patch_json_request_body_if_changed(body, |obj| {
            if let Some(contents) = obj.get_mut("contents").and_then(|v| v.as_array_mut()) {
                inject_gemini_thought_signatures_scoped(contents, &sig_scope);
                true
            } else {
                false
            }
        })
    }

    fn translate_non_streaming_response(
        &self,
        _target_format: TargetFormat,
        response_body: serde_json::Value,
    ) -> std::result::Result<openproxy_types::OpenAIResponse, CoreError> {
        deserialize_gemini_response(&response_body)
    }

    fn translate_system_one_response(
        &self,
        response_body: serde_json::Value,
    ) -> Result<SystemOneResponse> {
        decisions::translate(response_body)
    }
}
