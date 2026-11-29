use super::{
    AdapterAuthType, AdapterFormat, Arc, CoreError, DiscoveredModel, ModelId,
    PreparedSystemOneRequest, ProviderAdapter, ProviderAdapterConfig, ProviderId, Result,
    SystemOneChoiceIds, TargetFormat, UpstreamClient, build_discovered_model_full,
    fetch_models_with_auth,
};
use openproxy_types::systemone::{SystemOneQuestionType, SystemOneRequest, SystemOneResponse};

pub mod embeddings;
pub mod media;
pub mod translate;
pub mod types;

#[cfg(test)]
mod tests;

pub use embeddings::*;
pub use media::*;
pub use translate::*;
pub use types::*;

// Gemini Decisions allows at most 128 characters per choice criterion ID.
const MAX_CHOICE_ID_CHARS: usize = 128;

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
        let model_str = model.as_str();
        if model_str.contains('/') {
            let safe_model = model_str.replace('/', "");
            format!(
                "{}/models/{}:streamGenerateContent?alt=sse",
                self.config.base_url, safe_model
            )
        } else {
            format!(
                "{}/models/{}:streamGenerateContent?alt=sse",
                self.config.base_url, model_str
            )
        }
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
        let model_str = model.as_str();
        let safe_model = model_str.replace('/', "");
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

    /// Translate a SystemOne request into a Gemini Decisions API payload:
    ///
    /// ```json
    /// {
    ///   "model": "<upstream model>",
    ///   "input": [{ "type": "text", "text": "<state>" }],
    ///   "questions": { "<name>": { "type": "...", "instructions": "...", "criteria": ... } }
    /// }
    /// ```
    fn prepare_system_one_request(
        &self,
        req: &SystemOneRequest,
        upstream_model: &str,
    ) -> Result<PreparedSystemOneRequest> {
        let state_text = match &req.state {
            serde_json::Value::String(s) => s.clone(),
            other => serde_json::to_string(other)
                .map_err(|e| CoreError::Internal(format!("serialize systemone state: {e}")))?,
        };
        let mut questions = serde_json::Map::with_capacity(req.questions.len());
        let mut choice_ids = SystemOneChoiceIds::default();
        for (name, q) in &req.questions {
            let mut obj = serde_json::Map::new();
            obj.insert(
                "type".into(),
                serde_json::Value::String(q.question_type.as_str().into()),
            );
            obj.insert(
                "instructions".into(),
                serde_json::Value::String(q.instructions.clone()),
            );
            if let Some(criteria) = q.effective_criteria() {
                let mut criteria = criteria.into_owned();
                if q.question_type == SystemOneQuestionType::Choice
                    && let Some(options) = criteria.as_object_mut()
                {
                    choice_ids.shorten(name, options, MAX_CHOICE_ID_CHARS);
                }
                obj.insert("criteria".into(), criteria);
            }
            questions.insert(name.clone(), serde_json::Value::Object(obj));
        }
        let payload = serde_json::json!({
            "model": upstream_model,
            "input": [{ "type": "text", "text": state_text }],
            "questions": serde_json::Value::Object(questions),
        });
        let body = serde_json::to_vec(&payload)
            .map(bytes::Bytes::from)
            .map_err(|e| CoreError::Internal(format!("serialize decisions payload: {e}")))?;
        Ok(PreparedSystemOneRequest { body, choice_ids })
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
        _resolved_target: &openproxy_types::context::ResolvedTarget,
    ) -> std::result::Result<bytes::Bytes, openproxy_types::error::CoreError> {
        let supports_thinking = gemini_model_supports_thinking(model.as_str());
        crate::adapters::traits::patch_json_request_body(body, |obj| {
            if !supports_thinking {
                if let Some(gen_cfg) = obj
                    .get_mut("generationConfig")
                    .and_then(|v| v.as_object_mut())
                {
                    gen_cfg.remove("thinkingConfig");
                }
            } else if let Some(contents) = obj.get_mut("contents").and_then(|v| v.as_array_mut()) {
                inject_gemini_thought_signatures(contents);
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

    /// Parse a Gemini Decisions API response into a SystemOneResponse.
    ///
    /// Upstream shape:
    /// `{"answers": {name: {type, noul|choice|score, confidence, ...}},
    ///   "usage": {"total_tokens": N, "input_tokens_by_modality": [...]}}`.
    /// Google's usage block is not the SystemOne usage shape, so it is
    /// normalized here: `input_tokens` = sum of per-modality tokens when
    /// present, otherwise `total_tokens`. `output_tokens` stays 0 — the
    /// decisions API returns structured answers, not generated text.
    fn translate_system_one_response(
        &self,
        response_body: serde_json::Value,
    ) -> Result<SystemOneResponse> {
        let obj = response_body
            .as_object()
            .ok_or_else(|| CoreError::Parse("decisions response: expected object".into()))?;
        let answers_val = obj
            .get("answers")
            .cloned()
            .ok_or_else(|| CoreError::Parse("decisions response: missing 'answers'".into()))?;
        let answers: std::collections::BTreeMap<
            String,
            openproxy_types::systemone::SystemOneAnswer,
        > = serde_json::from_value(answers_val)
            .map_err(|e| CoreError::Parse(format!("decisions answers: {e}")))?;

        let usage = obj.get("usage").and_then(|u| {
            let total = u.get("total_tokens").and_then(serde_json::Value::as_u64);
            let by_modality: u64 = u
                .get("input_tokens_by_modality")
                .and_then(serde_json::Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|e| e.get("tokens").and_then(serde_json::Value::as_u64))
                        .sum()
                })
                .unwrap_or(0);
            let input = if by_modality > 0 { by_modality } else { total? };
            Some(openproxy_types::systemone::SystemOneUsage {
                input_tokens: input,
                output_tokens: 0,
                total_tokens: total,
            })
        });

        Ok(SystemOneResponse {
            model: None,
            answers,
            usage,
        })
    }
}
