use super::PreparedSystemOneRequest;
use crate::upstream::UpstreamClient;
use bytes::Bytes;
use openproxy_types::{
    CoreError, DiscoveredModel, ModelId, ProviderId, ProviderMetadata, Result, ResultExt,
    TargetFormat,
};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderAdapterConfig {
    pub id: ProviderId,
    pub name: String,
    pub base_url: String,
    pub auth_type: AdapterAuthType,
    pub format: AdapterFormat,
    pub extra_headers: Vec<(String, String)>,
    pub anonymous_fallback: bool,
    pub rate_limit_scope: String,
    /// Per-provider loopback opt-in (audit H-3). True only for custom
    /// adapters built from a provider row whose `allow_loopback` column is
    /// set; built-in providers never opt in. The pipeline dispatcher copies
    /// it onto every upstream request for this provider, and the connector
    /// admits loopback addresses ONLY for those requests.
    pub allow_loopback: bool,
    /// Per-provider rate-limit machinery switch (migration 000137). Default
    /// true: predictive evaluate/acquire gating and account rate_limited_until
    /// arming behave as before. When false, every gate for this provider
    /// treats targets as ready and results never arm the window.
    #[serde(default = "default_predictive_rate_limit_enabled")]
    pub predictive_rate_limit_enabled: bool,
}

fn default_predictive_rate_limit_enabled() -> bool {
    true
}

impl ProviderAdapterConfig {
    /// Returns `Some(true)` to force streaming, `Some(false)` to force non-streaming (unary),
    /// or `None` for default/automatic behavior.
    pub fn forced_streaming(&self) -> Option<bool> {
        for (k, v) in &self.extra_headers {
            let k_lower = k.to_ascii_lowercase();
            if k_lower == "x-openproxy-stream"
                || k_lower == "x-openproxy-streaming"
                || k_lower == "x-openproxy-stream-mode"
                || k_lower == "x-openproxy-force-stream"
            {
                let v_lower = v.trim().to_ascii_lowercase();
                if v_lower == "false"
                    || v_lower == "0"
                    || v_lower == "off"
                    || v_lower == "unary"
                    || v_lower == "never"
                {
                    return Some(false);
                } else if v_lower == "true"
                    || v_lower == "1"
                    || v_lower == "on"
                    || v_lower == "stream"
                    || v_lower == "streaming"
                    || v_lower == "always"
                {
                    return Some(true);
                }
            }
        }
        None
    }

    /// Returns the configured prompt cache TTL if non-empty and not "auto".
    pub fn prompt_cache_ttl(&self) -> Option<&str> {
        for (k, v) in &self.extra_headers {
            let k_lower = k.to_ascii_lowercase();
            if k_lower == "x-openproxy-prompt-cache-ttl" || k_lower == "x-openproxy-cache-ttl" {
                let v_trimmed = v.trim();
                if !v_trimmed.is_empty() && !v_trimmed.eq_ignore_ascii_case("auto") {
                    return Some(v_trimmed);
                }
            }
        }
        None
    }
}

pub type AdapterAuthType = openproxy_types::AuthType;
pub type AdapterFormat = openproxy_types::ProviderFormat;

pub fn inject_model_and_serialize<T: Serialize>(
    req: &T,
    upstream_model: &str,
) -> std::result::Result<Bytes, CoreError> {
    use bytes::BufMut as _;

    let mut val = serde_json::to_value(req).map_err(|e| CoreError::Validation(e.to_string()))?;
    if let Some(obj) = val.as_object_mut() {
        obj.insert(
            "model".to_string(),
            serde_json::Value::String(upstream_model.to_string()),
        );
    }
    let mut writer = bytes::BytesMut::with_capacity(512).writer();
    serde_json::to_writer(&mut writer, &val).map_err(|e| CoreError::Validation(e.to_string()))?;
    Ok(writer.into_inner().freeze())
}

pub fn patch_json_request_body<F>(
    body: bytes::Bytes,
    patcher: F,
) -> std::result::Result<bytes::Bytes, openproxy_types::error::CoreError>
where
    F: FnOnce(&mut serde_json::Map<String, serde_json::Value>),
{
    patch_json_request_body_if_changed(body, |obj| {
        patcher(obj);
        true
    })
}

/// Like [`patch_json_request_body`], but skips re-serializing and returns the
/// original `Bytes` buffer untouched when `patcher` reports no mutation (`false`).
pub fn patch_json_request_body_if_changed<F>(
    body: bytes::Bytes,
    patcher: F,
) -> std::result::Result<bytes::Bytes, openproxy_types::error::CoreError>
where
    F: FnOnce(&mut serde_json::Map<String, serde_json::Value>) -> bool,
{
    use bytes::BufMut as _;

    if body.is_empty() {
        return Ok(body);
    }
    let mut val: serde_json::Value = serde_json::from_slice(&body)
        .map_err(|e| openproxy_types::error::CoreError::Parse(e.to_string()))?;

    let changed = val.as_object_mut().is_some_and(patcher);
    if !changed {
        return Ok(body);
    }

    let mut writer = bytes::BytesMut::with_capacity(body.len().saturating_add(64)).writer();
    serde_json::to_writer(&mut writer, &val)
        .map_err(|e| openproxy_types::error::CoreError::Parse(e.to_string()))?;
    Ok(writer.into_inner().freeze())
}

/// Resolves the wire format a provider speaks.
///
/// `Mixed` is the only format that defers to the model row, because the
/// provider hosts models in more than one dialect. Shared by the chat pipeline
/// and the embeddings dispatch so the two cannot drift apart.
pub fn resolve_target_format(format: AdapterFormat, fallback: TargetFormat) -> TargetFormat {
    match format {
        AdapterFormat::Mixed => fallback,
        AdapterFormat::Openai => TargetFormat::Openai,
        AdapterFormat::Anthropic => TargetFormat::Anthropic,
        AdapterFormat::Responses => TargetFormat::Responses,
        AdapterFormat::Atomesus => TargetFormat::Atomesus,
        AdapterFormat::CommandCodeGo => TargetFormat::CommandCodeGo,
        AdapterFormat::Gemini => TargetFormat::Gemini,
        AdapterFormat::SystemOne => TargetFormat::SystemOne,
        AdapterFormat::Devin => TargetFormat::Devin,
    }
}

pub(crate) fn target_format_path(target_format: TargetFormat) -> &'static str {
    match target_format {
        TargetFormat::Openai | TargetFormat::Gemini => "/chat/completions",
        TargetFormat::Anthropic => "/messages",
        TargetFormat::Responses => "/responses",
        TargetFormat::Atomesus => "/chat/atomesus",
        TargetFormat::CommandCodeGo => "/alpha/generate",
        TargetFormat::SystemOne => "/systemone",
        TargetFormat::Devin => "/exa.api_server_pb.ApiServerService/GetChatMessage",
    }
}

/// Appends `?beta=true` (or `&beta=true`) to Anthropic `/messages` URLs when
/// `client_profile` is [`openproxy_types::ClientProfile::ClaudeCode`], without
/// altering the path or duplicating an existing `beta=` query parameter.
#[must_use]
pub fn apply_client_profile_url(
    url: String,
    target_format: TargetFormat,
    client_profile: Option<openproxy_types::ClientProfile>,
) -> String {
    if target_format != TargetFormat::Anthropic
        || client_profile != Some(openproxy_types::ClientProfile::ClaudeCode)
    {
        return url;
    }
    if let Some((_, query)) = url.split_once('?') {
        let has_beta = query
            .split('&')
            .any(|part| part == "beta" || part.starts_with("beta="));
        if has_beta {
            url
        } else if query.is_empty() {
            format!("{url}beta=true")
        } else {
            format!("{url}&beta=true")
        }
    } else {
        format!("{url}?beta=true")
    }
}

pub type LocalSystemOneExecutor = fn(
    &openproxy_types::systemone::SystemOneRequest,
) -> Result<openproxy_types::systemone::SystemOneResponse>;

pub(crate) fn sanitize_url_path_segment(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for ch in segment.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.') {
            out.push(ch);
        }
    }
    while out.contains("..") {
        out = out.replace("..", "");
    }
    out.trim_matches('.').to_string()
}

pub trait ProviderAdapter: Send + Sync {
    fn id(&self) -> &ProviderId {
        &self.config().id
    }

    fn config(&self) -> &ProviderAdapterConfig;

    fn config_mut(&mut self) -> Option<&mut ProviderAdapterConfig> {
        None
    }

    /// Snapshot any request-scoped contract state into `self`.
    ///
    /// Called exactly once per (request, provider) by
    /// [`ProviderAdapter::pinned_for_request`]. Providers whose
    /// request-scoped identity — contract generation, session id, capability
    /// beta, signing material — can be refreshed between the moment the body
    /// is wrapped and the moment the request is signed must freeze that value
    /// here, so every consumer of the same request observes the same
    /// generation instead of a mix of old and new.
    ///
    /// The default implementation is a no-op: providers without
    /// request-scoped state need not override it.
    fn pin_request_contract(&mut self) {}

    /// Return a request-local clone of this adapter with its request-scoped
    /// contract pinned.
    ///
    /// The clone is what the pipeline pins per (request, provider): the
    /// original adapter held by `PipelineConfig::adapters` may be refreshed
    /// afterwards without affecting requests that are already pinned.
    fn pinned_for_request(&self) -> Self
    where
        Self: Sized + Clone,
    {
        let mut pinned = self.clone();
        pinned.pin_request_contract();
        pinned
    }

    fn metadata(&self) -> ProviderMetadata {
        let built_in = true;
        ProviderMetadata {
            built_in,
            deletable: !built_in,
            supports_quota: false,
            quota_refresh_supported: false,
            requires_oauth: false,
            oauth_refresh_lead_seconds: None,
        }
    }

    fn models_dev_canonical_ids(&self) -> &'static [&'static str] {
        &[]
    }

    fn is_anonymous_fallback(&self) -> bool {
        false
    }

    fn auth_type(&self) -> AdapterAuthType {
        self.config().auth_type
    }

    fn format(&self) -> AdapterFormat {
        self.config().format
    }

    fn build_chat_url(&self, target_format: TargetFormat, model: &ModelId) -> String {
        let base_url = &self.config().base_url;
        if self.format() == AdapterFormat::Gemini {
            let safe_model = sanitize_url_path_segment(model.as_str());
            let trimmed = base_url.trim_end_matches('/');
            return format!("{trimmed}/models/{safe_model}:streamGenerateContent?alt=sse");
        }
        let eff_format = resolve_target_format(self.format(), target_format);
        format!("{base_url}{}", target_format_path(eff_format))
    }

    fn build_chat_url_for_account(
        &self,
        target_format: TargetFormat,
        model: &ModelId,
        _account_label: &str,
    ) -> String {
        self.build_chat_url(target_format, model)
    }

    fn build_transcription_url(&self) -> String {
        format!("{}/audio/transcriptions", self.config().base_url)
    }

    fn build_translation_url(&self) -> String {
        format!("{}/audio/translations", self.config().base_url)
    }

    fn build_speech_url(&self) -> String {
        format!("{}/audio/speech", self.config().base_url)
    }

    fn build_embeddings_url(&self, model: &ModelId) -> String {
        let _ = model;
        format!("{}/embeddings", self.config().base_url)
    }

    fn format_embedding_request(
        &self,
        _target_format: TargetFormat,
        req: &openproxy_types::embeddings::EmbeddingRequest,
        upstream_model: &str,
    ) -> std::result::Result<bytes::Bytes, openproxy_types::error::CoreError> {
        inject_model_and_serialize(req, upstream_model)
    }

    /// Translates a non-OpenAI embeddings response body into the canonical
    /// [`EmbeddingResponse`].
    ///
    /// The default is the identity, which is correct for every provider whose
    /// embeddings endpoint already speaks OpenAI. Providers that use a
    /// different envelope (Gemini returns `{"embedding":{"values":[...]}}`)
    /// override this. Unlike chat, embeddings have no streaming variant, so
    /// there is only one hook.
    fn translate_embedding_response(
        &self,
        response_body: serde_json::Value,
    ) -> std::result::Result<
        openproxy_types::embeddings::EmbeddingResponse,
        openproxy_types::error::CoreError,
    > {
        serde_json::from_value(response_body).ctx_parse("failed to parse embedding response")
    }

    fn build_image_url(&self) -> String {
        format!("{}/images/generations", self.config().base_url)
    }

    fn build_image_edits_url(&self) -> String {
        format!("{}/images/edits", self.config().base_url)
    }

    fn build_image_variations_url(&self) -> String {
        format!("{}/images/variations", self.config().base_url)
    }

    fn format_image_request(
        &self,
        req: &openproxy_types::images::ImageGenerationRequest,
        upstream_model: &str,
    ) -> std::result::Result<bytes::Bytes, openproxy_types::error::CoreError> {
        inject_model_and_serialize(req, upstream_model)
    }

    fn build_video_url(&self) -> String {
        format!("{}/video/generations", self.config().base_url)
    }

    /// A host-local decision engine, when present and ready. No upstream is contacted.
    fn local_system_one_executor(&self) -> Option<LocalSystemOneExecutor> {
        None
    }

    fn build_system_one_url(&self) -> String {
        format!("{}/systemone", self.config().base_url.trim_end_matches('/'))
    }

    /// Parse an upstream SystemOne/decisions response body into
    /// [`SystemOneResponse`]. Default: the body already IS the SystemOne
    /// shape (Jev/Laya/TypeSafe). Adapters that proxy a different wire
    /// format (e.g. Gemini `POST /decisions`) override this.
    fn translate_system_one_response(
        &self,
        response_body: serde_json::Value,
    ) -> std::result::Result<
        openproxy_types::systemone::SystemOneResponse,
        openproxy_types::error::CoreError,
    > {
        serde_json::from_value(response_body).map_err(|e| {
            openproxy_types::error::CoreError::Parse(format!("systemone response: {e}"))
        })
    }

    /// Prepare the wire payload and any request-scoped choice ID translations.
    fn prepare_system_one_request(
        &self,
        req: &openproxy_types::systemone::SystemOneRequest,
        upstream_model: &str,
    ) -> Result<PreparedSystemOneRequest> {
        let mut normalized = req.clone();
        for q in normalized.questions.values_mut() {
            if q.criteria.is_none() {
                q.criteria = q.effective_criteria().map(std::borrow::Cow::into_owned);
            }
        }
        Ok(PreparedSystemOneRequest {
            body: inject_model_and_serialize(&normalized, upstream_model)?,
            response_context: Default::default(),
        })
    }

    /// Format only the wire payload for inspection. Dispatchers that consume
    /// the response must keep the context returned by `prepare_system_one_request`.
    fn format_system_one_request(
        &self,
        req: &openproxy_types::systemone::SystemOneRequest,
        upstream_model: &str,
    ) -> Result<Bytes> {
        self.prepare_system_one_request(req, upstream_model)
            .map(|prepared| prepared.body)
    }

    fn build_auth_header(&self, api_key: &str) -> Option<(String, String)> {
        match self.config().auth_type {
            AdapterAuthType::Bearer | AdapterAuthType::OAuth => {
                Some(crate::upstream::bearer_auth_header(api_key))
            }
            AdapterAuthType::GoogApiKey => Some(("x-goog-api-key".into(), api_key.to_string())),
            AdapterAuthType::XApiKey => Some(("x-api-key".into(), api_key.to_string())),
            AdapterAuthType::None => None,
        }
    }

    fn build_headers(
        &self,
        api_key: &str,
        _target_format: TargetFormat,
        _model: &ModelId,
    ) -> Vec<(String, String)> {
        let mut headers = Vec::with_capacity(2 + self.config().extra_headers.len());
        if let Some((name, value)) = self.build_auth_header(api_key) {
            headers.push((name, value));
        }
        headers.push(("Content-Type".into(), "application/json".into()));
        for (k, v) in &self.config().extra_headers {
            headers.push((k.clone(), v.clone()));
        }
        headers
    }

    fn forced_streaming(&self) -> Option<bool> {
        self.config().forced_streaming()
    }

    fn models_url(&self) -> Option<String> {
        Some(format!("{}/models", self.config().base_url))
    }

    fn models_url_for_account(&self, _account_label: &str) -> Option<String> {
        self.models_url()
    }

    fn fetch_models(
        &self,
        upstream_client: &Arc<UpstreamClient>,
        api_key: &str,
    ) -> impl std::future::Future<Output = Result<Vec<DiscoveredModel>>> + Send {
        async move {
            let url = self
                .models_url()
                .ok_or_else(|| CoreError::Internal(format!("{}: models_url is None", self.id())))?;
            let target_format = self.format().default_target_format();
            super::discovery::fetch_openai_models(
                &url,
                upstream_client,
                api_key,
                self.id().as_str(),
                target_format,
                self.config().allow_loopback,
            )
            .await
        }
    }

    fn fetch_models_for_account(
        &self,
        upstream_client: &Arc<UpstreamClient>,
        api_key: &str,
        _account_label: &str,
    ) -> impl std::future::Future<Output = Result<Vec<DiscoveredModel>>> + Send {
        async move { self.fetch_models(upstream_client, api_key).await }
    }

    fn fetch_models_with_proxy(
        &self,
        upstream_client: &Arc<UpstreamClient>,
        api_key: &str,
        _proxy_url: Option<&str>,
    ) -> impl std::future::Future<Output = Result<Vec<DiscoveredModel>>> + Send {
        self.fetch_models(upstream_client, api_key)
    }

    fn fetch_models_for_account_with_proxy(
        &self,
        upstream_client: &Arc<UpstreamClient>,
        api_key: &str,
        account_label: &str,
        _proxy_url: Option<&str>,
    ) -> impl std::future::Future<Output = Result<Vec<DiscoveredModel>>> + Send {
        self.fetch_models_for_account(upstream_client, api_key, account_label)
    }

    fn fetch_quota(
        &self,
        upstream_client: &Arc<UpstreamClient>,
        api_key: &str,
        access_token: Option<&str>,
        provider_specific: Option<&str>,
    ) -> impl std::future::Future<Output = Option<Result<openproxy_types::AccountQuota>>> + Send
    {
        self.fetch_quota_with_proxy(
            upstream_client,
            api_key,
            access_token,
            provider_specific,
            None,
        )
    }

    fn fetch_quota_with_proxy(
        &self,
        _: &Arc<UpstreamClient>,
        _: &str,
        _: Option<&str>,
        _: Option<&str>,
        _: Option<&str>,
    ) -> impl std::future::Future<Output = Option<Result<openproxy_types::AccountQuota>>> + Send
    {
        std::future::ready(None)
    }

    fn normalize_openai_request(&self, view: &mut openproxy_types::OpenAIRequestView) {
        if view.extra.contains_key("disabled") {
            view.extra.to_mut().remove("disabled");
        }
    }

    fn wrap_request_body(
        &self,
        body: bytes::Bytes,
        _target_format: TargetFormat,
        _model: &ModelId,
        _resolved_target: &openproxy_types::context::ResolvedTarget,
    ) -> std::result::Result<bytes::Bytes, openproxy_types::error::CoreError> {
        Ok(body)
    }

    /// Finalize a provider request body just before dispatch.
    ///
    /// Runs after body formatting, request-body wrapping, provider-configured
    /// parameter stripping and provider target-header propagation. Adapters may
    /// use it to keep the body coherent with the headers that were just
    /// finalized (session identity, capability betas, request signing, ...).
    ///
    /// The default implementation is the identity transform: it returns the
    /// body unchanged and leaves `headers` untouched.
    fn finalize_request(
        &self,
        body: bytes::Bytes,
        _headers: &mut Vec<(String, String)>,
        _target_format: TargetFormat,
        _model: &ModelId,
        _resolved_target: &openproxy_types::context::ResolvedTarget,
    ) -> std::result::Result<bytes::Bytes, openproxy_types::error::CoreError> {
        Ok(body)
    }

    fn format_request(
        &self,
        target_format: TargetFormat,
        req: &openproxy_types::OpenAIRequest,
        model: &ModelId,
        messages: &[openproxy_types::OpenAIMessage],
        stream: bool,
    ) -> std::result::Result<bytes::Bytes, openproxy_types::error::CoreError> {
        if target_format == TargetFormat::Gemini {
            return crate::adapters::gemini::serialize_gemini_request_with_model(
                req,
                messages,
                Some(model.as_str()),
            );
        }
        let mut view =
            openproxy_types::OpenAIRequestView::new(req, model.as_str(), messages, stream);
        self.normalize_openai_request(&mut view);
        serde_json::to_vec(&view)
            .map(bytes::Bytes::from)
            .ctx_parse("serialize openai request")
    }

    fn translate_non_streaming_response(
        &self,
        target_format: TargetFormat,
        response_body: serde_json::Value,
    ) -> std::result::Result<openproxy_types::OpenAIResponse, openproxy_types::error::CoreError>
    {
        if target_format == TargetFormat::Gemini {
            return crate::adapters::gemini::GeminiAdapter::new()
                .translate_non_streaming_response(target_format, response_body);
        }
        <openproxy_types::OpenAIResponse as serde::Deserialize>::deserialize(&response_body)
            .ctx_parse("parse openai response")
    }
}

pub fn build_spoofer_headers(
    auth: Option<(String, String)>,
    spoofer: &impl crate::spoofer::ClientSpoofer,
    extra_headers: &[(String, String)],
) -> Vec<(String, String)> {
    build_spoofer_headers_from(auth, spoofer.headers(), extra_headers)
}

/// El mismo ensamblado con los headers del spoofer ya resueltos.
///
/// Existe para que un adaptador pueda anclar esos headers a un snapshot de
/// contrato congelado por petición (ver
/// [`ProviderAdapter::pin_request_contract`]) en vez de volver a leer el
/// perfil activo: el pin debe alimentar headers y body por igual.
pub fn build_spoofer_headers_from(
    auth: Option<(String, String)>,
    spoofer_headers: Vec<(String, String)>,
    extra_headers: &[(String, String)],
) -> Vec<(String, String)> {
    let mut headers = Vec::with_capacity(8 + extra_headers.len());
    if let Some(auth) = auth {
        headers.push(auth);
    }
    headers.push(("Content-Type".into(), "application/json".into()));
    headers.extend(spoofer_headers);
    crate::spoofer::merge_header_refs(&mut headers, extra_headers);
    headers
}

#[cfg(test)]
#[path = "../../tests/unit/adapters__traits__tests.rs"]
mod tests;
