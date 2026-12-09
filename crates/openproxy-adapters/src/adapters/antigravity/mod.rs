use super::{
    AdapterAuthType, AdapterFormat, Arc, Bytes, CancellationToken, CoreError, DiscoveredModel,
    ModelId, ProviderAdapter, ProviderAdapterConfig, ProviderId, Result, TargetFormat,
    TimeoutProfile, UpstreamClient, UpstreamRequest,
};
use crate::spoofer::{AntigravitySpoofer, ClientSpoofer};
use openproxy_types::ResultExt;

pub mod quota;
pub mod sanitizer;
#[cfg(test)]
#[path = "../../../tests/unit/adapters__antigravity__tests/mod.rs"]
mod tests;
pub mod tokens;
pub(crate) mod wire;

pub use quota::{
    NORMALIZED_BASE, normalize_quota_fraction, parse_antigravity_models_response,
    parse_antigravity_user_quota_summary, prune_plan_cache,
};
pub use sanitizer::PromptSanitizer;
pub use tokens::{
    COUNT_TOKENS_URL, LOAD_CODE_ASSIST_URL, ONBOARD_USER_URL, SENTINEL_SIGNATURE, count_tokens,
    count_tokens_with_zdr, load_code_assist, onboard_user, parse_total_tokens,
};
pub(crate) use wire::{
    adjust_claude_thinking_config, generate_stable_antigravity_session_id,
    normalize_antigravity_session_id, normalize_gemini_wire_keys, sanitize_antigravity_contents,
};

pub const DEFAULT_ANTIGRAVITY_BASE_URL: &str = "https://daily-cloudcode-pa.googleapis.com";

// Model ids are sent to the upstream verbatim: they come from
// `fetchAvailableModels` and are already physical. Do not reintroduce a
// translation table here. The one that used to live at this spot mapped
// `gemini-3.1-pro*` to the retired `gemini-pro-agent` codename and every 3.x
// flash to `gemini-3-flash-agent`; neither target appears in any account's
// catalog, so those requests were rejected with
// `503 No accounts available with quota for model`. Aliases belong in the
// combo/model catalog, where they can be resolved per account.

#[derive(Clone, Debug, serde::Serialize)]
pub struct AntigravityAdapter {
    config: ProviderAdapterConfig,
}

impl<'de> serde::Deserialize<'de> for AntigravityAdapter {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(serde::Deserialize)]
        struct Helper {
            config: ProviderAdapterConfig,
        }
        let helper = Helper::deserialize(deserializer)?;
        Ok(Self {
            config: helper.config,
        })
    }
}

impl AntigravityAdapter {
    pub fn new() -> Self {
        Self {
            config: ProviderAdapterConfig {
                id: ProviderId::new("antigravity"),
                name: "Google Antigravity".into(),
                anonymous_fallback: false,
                rate_limit_scope: "account".into(),
                allow_loopback: false,
                predictive_rate_limit_enabled: true,
                base_url: DEFAULT_ANTIGRAVITY_BASE_URL.into(),
                auth_type: AdapterAuthType::OAuth,
                format: AdapterFormat::Gemini,
                extra_headers: vec![],
            },
        }
    }

    fn extract_antigravity_model_capabilities(
        model_data: &serde_json::Value,
    ) -> openproxy_types::ModelCapabilities {
        let supports_thinking = model_data
            .get("supportsThinking")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let supports_images = model_data
            .get("supportsImages")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let tool_formatter_type = model_data
            .get("toolFormatterType")
            .and_then(|v| v.as_str())
            .is_some();
        let supports_cumulative_context = model_data
            .get("supportsCumulativeContext")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);

        openproxy_types::ModelCapabilities {
            vision: Some(supports_images),
            tool_calling: Some(tool_formatter_type || supports_cumulative_context),
            reasoning: Some(supports_thinking),
            thinking: Some(supports_thinking),
            attachment: Some(supports_images),
            ..Default::default()
        }
    }

    fn map_antigravity_discovered_model(
        model_id: &str,
        model_data: &serde_json::Value,
    ) -> DiscoveredModel {
        let display_name = model_data
            .get("displayName")
            .and_then(|d| d.as_str())
            .map(std::string::ToString::to_string);

        let context_length = model_data
            .get("maxTokens")
            .and_then(serde_json::Value::as_u64)
            .or_else(|| {
                model_data
                    .get("contextLength")
                    .and_then(serde_json::Value::as_u64)
            })
            .map(|v| v as i64);

        let max_output_tokens = model_data
            .get("maxOutputTokens")
            .and_then(serde_json::Value::as_u64)
            .map(|v| v as i64)
            .or(Some(8192));

        let capabilities = Self::extract_antigravity_model_capabilities(model_data);

        DiscoveredModel {
            model_id: ModelId::new(model_id),
            display_name,
            target_format: TargetFormat::Gemini,
            context_length,
            max_output_tokens,
            input_modalities: None,
            output_modalities: None,
            model_type: Some("chat".to_string()),
            family: None,
            capabilities: Some(capabilities),
        }
    }

    /// Parse fetchAvailableModels response into DiscoveredModel list.
    pub fn parse_models_response(body: &serde_json::Value) -> Option<Vec<DiscoveredModel>> {
        let models_obj = body.get("models")?.as_object()?;
        tracing::debug!(
            model_count = models_obj.len(),
            "Antigravity fetchAvailableModels parsed"
        );
        let models: Vec<DiscoveredModel> = models_obj
            .iter()
            .map(|(k, v)| Self::map_antigravity_discovered_model(k, v))
            .collect();

        (!models.is_empty()).then_some(models)
    }
}

crate::adapters::derive_default_from_new!(AntigravityAdapter);

impl ProviderAdapter for AntigravityAdapter {
    crate::adapters::impl_adapter_config!();

    fn metadata(&self) -> openproxy_types::ProviderMetadata {
        let mut meta = openproxy_types::ProviderMetadata {
            built_in: true,
            deletable: false,
            supports_quota: true,
            quota_refresh_supported: true,
            requires_oauth: true,
            oauth_refresh_lead_seconds: Some(300),
        };
        if self.id().as_str() == "antigravity" || self.id().as_str() == "agy" {
            meta.supports_quota = true;
            meta.quota_refresh_supported = true;
        }
        meta
    }

    fn build_chat_url(&self, _target_format: TargetFormat, _model: &ModelId) -> String {
        format!(
            "{}/v1internal:streamGenerateContent?alt=sse",
            self.config.base_url
        )
    }

    fn models_url(&self) -> Option<String> {
        None
    }

    fn format_request(
        &self,
        _target_format: TargetFormat,
        req: &openproxy_types::OpenAIRequest,
        model: &ModelId,
        messages: &[openproxy_types::OpenAIMessage],
        _stream: bool,
    ) -> std::result::Result<bytes::Bytes, CoreError> {
        crate::adapters::gemini::serialize_gemini_request_with_model(
            req,
            messages,
            Some(model.as_str()),
        )
    }

    fn translate_non_streaming_response(
        &self,
        _target_format: TargetFormat,
        response_body: serde_json::Value,
    ) -> std::result::Result<openproxy_types::OpenAIResponse, CoreError> {
        crate::adapters::gemini::deserialize_gemini_response(&response_body)
    }

    fn build_headers(
        &self,
        api_key: &str,
        _target_format: TargetFormat,
        _model: &ModelId,
    ) -> Vec<(String, String)> {
        super::build_spoofer_headers(
            Some(crate::upstream::bearer_auth_header(api_key)),
            &AntigravitySpoofer::new(),
            &self.config.extra_headers,
        )
    }

    fn finalize_request(
        &self,
        body: bytes::Bytes,
        headers: &mut Vec<(String, String)>,
        _target_format: TargetFormat,
        model: &ModelId,
        _resolved_target: &openproxy_types::context::ResolvedTarget,
    ) -> std::result::Result<bytes::Bytes, CoreError> {
        let physical_model = model.as_str();
        crate::antigravity_headers::finalize_antigravity_content_headers(headers, physical_model);
        Ok(body)
    }

    fn wrap_request_body(
        &self,
        body: bytes::Bytes,
        target_format: TargetFormat,
        model: &ModelId,
        resolved_target: &openproxy_types::context::ResolvedTarget,
    ) -> Result<bytes::Bytes> {
        if target_format == TargetFormat::Gemini {
            let mut json = serde_json::from_slice::<serde_json::Value>(&body)
                .ctx_parse("failed to parse gemini request")?;
            let project = crate::antigravity_headers::resolve_antigravity_project(
                resolved_target
                    .custom_meta
                    .as_deref()
                    .and_then(|m| m.antigravity_project.as_deref()),
            );
            let physical_model = model.as_str();
            let is_claude = physical_model.to_ascii_lowercase().contains("claude");

            if let Some(contents) = json.get_mut("contents") {
                let sig_scope =
                    crate::adapters::thought_signature_cache::scope_for_target(resolved_target);
                sanitize_antigravity_contents(contents, physical_model);
                tokens::inject_sentinel_thought_signatures_scoped(
                    contents,
                    physical_model,
                    &sig_scope,
                );
            }

            PromptSanitizer::sanitize_gemini_request(&mut json);

            if let Some(tools) = json.get_mut("tools") {
                crate::adapters::antigravity::sanitizer::normalize_antigravity_tools(tools);
            }

            normalize_gemini_wire_keys(&mut json);

            if let Some(gen_cfg) = json
                .get_mut("generationConfig")
                .and_then(|v| v.as_object_mut())
            {
                if !crate::adapters::gemini::gemini_model_supports_thinking(physical_model) {
                    gen_cfg.remove("thinkingConfig");
                } else if is_claude {
                    adjust_claude_thinking_config(gen_cfg);
                }
            }

            if let Some(existing_sid) = json.get("sessionId").and_then(|v| v.as_str()) {
                let normalized = normalize_antigravity_session_id(existing_sid);
                json["sessionId"] = serde_json::Value::String(normalized);
            } else {
                let sid = generate_stable_antigravity_session_id(json.get("contents"));
                json["sessionId"] = serde_json::Value::String(sid);
            }
            if let Some(obj) = json.as_object_mut() {
                obj.remove("safetySettings");
            }

            let is_image = physical_model.to_ascii_lowercase().contains("image");
            let sid = json
                .get("sessionId")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            let step = json
                .get("contents")
                .and_then(|v| v.as_array())
                .map_or(1, |arr| arr.len() as u64)
                .max(1);
            let (req_type, request_id) = if is_image {
                (
                    "image_gen",
                    format!(
                        "image_gen/{}/{}/12",
                        openproxy_types::time::now_ms(),
                        uuid::Uuid::new_v4()
                    ),
                )
            } else {
                (
                    "agent",
                    crate::antigravity_headers::build_official_request_id(sid, step),
                )
            };

            let wrapped = serde_json::json!({
                "project": project,
                "requestId": request_id,
                "request": json,
                "model": physical_model,
                "userAgent": crate::antigravity_headers::ANTIGRAVITY_USER_AGENT_TAG,
                "requestType": req_type
            });
            let wrapped_bytes = bytes::Bytes::from(
                serde_json::to_vec(&wrapped)
                    .ctx_parse("failed to serialize wrapped gemini request")?,
            );
            tracing::debug!(
                request_type = %req_type,
                request_id = %request_id,
                model = %physical_model,
                "Antigravity wrapped gemini request prepared"
            );
            return Ok(wrapped_bytes);
        }
        Ok(body)
    }

    async fn fetch_models(
        &self,
        upstream_client: &Arc<UpstreamClient>,
        api_key: &str,
    ) -> Result<Vec<DiscoveredModel>> {
        if api_key.is_empty() {
            return Err(CoreError::Validation(
                "antigravity: api key or access token is required to fetch models".into(),
            ));
        }

        let endpoints = [
            "https://daily-cloudcode-pa.googleapis.com/v1internal:fetchAvailableModels",
            "https://cloudcode-pa.googleapis.com/v1internal:fetchAvailableModels",
        ];

        for endpoint in endpoints {
            if let Some(models) =
                fetch_antigravity_models_from_endpoint(upstream_client, api_key, endpoint).await
                && !models.is_empty()
            {
                return Ok(models);
            }
        }

        Err(CoreError::UpstreamConnection(
            "antigravity: failed to fetch available models from all endpoints".into(),
        ))
    }

    async fn fetch_quota_with_proxy(
        &self,
        upstream_client: &Arc<UpstreamClient>,
        _: &str,
        access_token: Option<&str>,
        _: Option<&str>,
        _: Option<&str>,
    ) -> Option<Result<openproxy_types::AccountQuota>> {
        if let Some(token) = access_token {
            Some(quota::fetch_antigravity_quota_local(upstream_client, token).await)
        } else {
            Some(Ok(openproxy_types::AccountQuota::with_error(
                "missing access_token or project_id for antigravity quota",
            )))
        }
    }
}

async fn fetch_antigravity_models_from_endpoint(
    upstream_client: &Arc<UpstreamClient>,
    api_key: &str,
    endpoint: &str,
) -> Option<Vec<DiscoveredModel>> {
    let mut req = UpstreamRequest::post_json(endpoint, Bytes::from_static(b"{}"));
    if let Err(e) = crate::antigravity_headers::insert_bearer(&mut req, api_key) {
        tracing::warn!("antigravity build bearer header for {endpoint}: {e} — skipping endpoint");
        return None;
    }
    AntigravitySpoofer::new().apply_to_request(&mut req);

    let cancel = CancellationToken::new();
    let resp = upstream_client
        .call(req, TimeoutProfile::ModelDiscovery, cancel)
        .await
        .ok()?;
    if !resp.status.is_success() {
        return None;
    }
    let body_bytes = resp.collect().await.ok()?;
    let json: serde_json::Value = serde_json::from_slice(&body_bytes).ok()?;
    AntigravityAdapter::parse_models_response(&json)
}
