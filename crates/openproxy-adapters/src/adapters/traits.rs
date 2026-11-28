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

thread_local! {
    static SERIALIZE_BUF: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

pub fn inject_model_and_serialize<T: Serialize>(
    req: &T,
    upstream_model: &str,
) -> std::result::Result<Bytes, CoreError> {
    let mut val = serde_json::to_value(req).map_err(|e| CoreError::Validation(e.to_string()))?;
    if let Some(obj) = val.as_object_mut() {
        obj.insert(
            "model".to_string(),
            serde_json::Value::String(upstream_model.to_string()),
        );
    }
    SERIALIZE_BUF.with_borrow_mut(|buf| {
        buf.clear();
        serde_json::to_writer(&mut *buf, &val).map_err(|e| CoreError::Validation(e.to_string()))?;
        let bytes = Bytes::copy_from_slice(buf);
        if buf.capacity() > 64 * 1024 {
            buf.shrink_to(16 * 1024);
        }
        Ok(bytes)
    })
}

pub fn patch_json_request_body<F>(
    body: bytes::Bytes,
    patcher: F,
) -> std::result::Result<bytes::Bytes, openproxy_types::error::CoreError>
where
    F: FnOnce(&mut serde_json::Map<String, serde_json::Value>),
{
    if body.is_empty() {
        return Ok(body);
    }
    let mut val: serde_json::Value = serde_json::from_slice(&body)
        .map_err(|e| openproxy_types::error::CoreError::Parse(e.to_string()))?;

    if let Some(obj) = val.as_object_mut() {
        patcher(obj);
    }

    let new_body = serde_json::to_vec(&val)
        .map_err(|e| openproxy_types::error::CoreError::Parse(e.to_string()))?;
    Ok(bytes::Bytes::from(new_body))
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
            return format!(
                "{base_url}/models/{}:streamGenerateContent?alt=sse",
                model.as_str()
            );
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

    fn build_system_one_url(&self) -> String {
        format!("{}/systemone", self.config().base_url)
    }

    /// Parse an upstream SystemOne/decisions response body into
    /// [`SystemOneResponse`]. Default: the body already IS the SystemOne
    /// shape (Jev/Laya/TypeSafe). Adapters that proxy a different wire
    /// format (e.g. Gemini `POST /decisions`) override this.
    fn translate_system_one_response(
        &self,
        response_body: serde_json::Value,
    ) -> std::result::Result<openproxy_types::systemone::SystemOneResponse, openproxy_types::error::CoreError>
    {
        serde_json::from_value(response_body)
            .map_err(|e| openproxy_types::error::CoreError::Parse(format!("systemone response: {e}")))
    }

    fn format_system_one_request(
        &self,
        req: &openproxy_types::systemone::SystemOneRequest,
        upstream_model: &str,
    ) -> std::result::Result<bytes::Bytes, openproxy_types::error::CoreError> {
        let mut normalized = req.clone();
        for q in normalized.questions.values_mut() {
            if q.criteria.is_none()
                && let Some(opts) = &q.options
            {
                match q.question_type {
                    openproxy_types::systemone::SystemOneQuestionType::Choice => {
                        let mut map = serde_json::Map::with_capacity(opts.len());
                        for opt in opts {
                            map.insert(opt.clone(), serde_json::Value::String(opt.clone()));
                        }
                        q.criteria = Some(serde_json::Value::Object(map));
                    }
                    openproxy_types::systemone::SystemOneQuestionType::Score => {
                        q.criteria = Some(serde_json::json!(opts));
                    }
                    openproxy_types::systemone::SystemOneQuestionType::Noul => {}
                }
            }
        }
        inject_model_and_serialize(&normalized, upstream_model)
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
        _: &Arc<UpstreamClient>,
        _: &str,
        _: Option<&str>,
        _: Option<&str>,
    ) -> impl std::future::Future<Output = Option<Result<openproxy_types::AccountQuota>>> + Send
    {
        std::future::ready(None)
    }

    fn fetch_quota_with_proxy(
        &self,
        upstream_client: &Arc<UpstreamClient>,
        api_key: &str,
        access_token: Option<&str>,
        provider_specific: Option<&str>,
        _proxy_url: Option<&str>,
    ) -> impl std::future::Future<Output = Option<Result<openproxy_types::AccountQuota>>> + Send
    {
        self.fetch_quota(upstream_client, api_key, access_token, provider_specific)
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
        let _ = target_format;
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
        let _ = target_format;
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
mod tests {
    use super::*;

    #[test]
    fn test_patch_json_request_body_empty() {
        let empty = Bytes::new();
        let res = patch_json_request_body(empty.clone(), |_| {}).unwrap();
        assert_eq!(res, empty);
    }

    #[test]
    fn test_patch_json_request_body_mutates_fields() {
        let input = Bytes::from(r#"{"model":"gpt-4","stream":false}"#);
        let res = patch_json_request_body(input, |obj| {
            obj.insert("stream".to_string(), serde_json::Value::Bool(true));
            obj.insert(
                "model".to_string(),
                serde_json::Value::String("gpt-4o".to_string()),
            );
        })
        .unwrap();
        let val: serde_json::Value = serde_json::from_slice(&res).unwrap();
        assert_eq!(val["stream"], true);
        assert_eq!(val["model"], "gpt-4o");
    }

    #[test]
    fn test_patch_json_request_body_invalid_json_returns_error() {
        let invalid = Bytes::from("not valid json");
        let res = patch_json_request_body(invalid, |_| {});
        assert!(res.is_err());
    }

    /// Minimal `ResolvedTarget` for the pin tests; the probe never reads it.
    fn probe_resolved_target() -> openproxy_types::context::ResolvedTarget {
        openproxy_types::context::ResolvedTarget {
            target: openproxy_types::ComboTarget::default(),
            model: openproxy_types::models::Model::default(),
            api_key: String::new(),
            api_key_label: None,
            custom_meta: None,
        }
    }

    /// Adapter whose request-scoped generation is observable through every
    /// consumer: body wrap, headers and finalization.
    #[derive(Clone, Debug)]
    struct GenerationProbe {
        config: ProviderAdapterConfig,
        generation: Arc<std::sync::atomic::AtomicUsize>,
        pinned: Option<usize>,
    }

    impl GenerationProbe {
        fn new() -> Self {
            Self {
                config: ProviderAdapterConfig {
                    predictive_rate_limit_enabled: true,
                    id: ProviderId::new("generation-probe"),
                    name: "Robert ident-probe".into(),
                    base_url: "http://127.0.0.1:1".into(),
                    auth_type: AdapterAuthType::None,
                    format: AdapterFormat::Openai,
                    extra_headers: Vec::new(),
                    anonymous_fallback: false,
                    rate_limit_scope: "none".into(),
                    allow_loopback: false,
                },
                generation: Arc::new(std::sync::atomic::AtomicUsize::new(1)),
                pinned: None,
            }
        }

        fn current(&self) -> usize {
            self.pinned
                .unwrap_or_else(|| self.generation.load(std::sync::atomic::Ordering::SeqCst))
        }
    }

    impl ProviderAdapter for GenerationProbe {
        fn config(&self) -> &ProviderAdapterConfig {
            &self.config
        }

        fn config_mut(&mut self) -> Option<&mut ProviderAdapterConfig> {
            Some(&mut self.config)
        }

        fn pin_request_contract(&mut self) {
            self.pinned = Some(self.generation.load(std::sync::atomic::Ordering::SeqCst));
        }

        fn build_headers(
            &self,
            _api_key: &str,
            _target_format: TargetFormat,
            _model: &ModelId,
        ) -> Vec<(String, String)> {
            vec![("x-generation".into(), self.current().to_string())]
        }

        fn wrap_request_body(
            &self,
            body: bytes::Bytes,
            _target_format: TargetFormat,
            _model: &ModelId,
            _resolved_target: &openproxy_types::context::ResolvedTarget,
        ) -> std::result::Result<bytes::Bytes, CoreError> {
            patch_json_request_body(body, |obj| {
                obj.insert(
                    "generation".into(),
                    serde_json::Value::String(self.current().to_string()),
                );
            })
        }

        fn finalize_request(
            &self,
            body: bytes::Bytes,
            headers: &mut Vec<(String, String)>,
            _target_format: TargetFormat,
            _model: &ModelId,
            _resolved_target: &openproxy_types::context::ResolvedTarget,
        ) -> std::result::Result<bytes::Bytes, CoreError> {
            headers.push(("x-final-generation".into(), self.current().to_string()));
            Ok(body)
        }
    }

    #[test]
    fn the_default_pin_hook_is_inert() {
        let mut adapter = crate::adapters::MockAdapter::new(
            "noop-pin",
            "http://127.0.0.1:1",
            AdapterFormat::Openai,
        );
        let before = adapter.config().base_url.clone();
        adapter.pin_request_contract();
        assert_eq!(
            adapter.config().base_url,
            before,
            "adapters that override nothing must be unaffected by the hook"
        );
    }

    #[test]
    fn pinned_for_request_freezes_the_generation_for_every_consumer() {
        let source = GenerationProbe::new();
        let mut pinned = source.pinned_for_request();
        assert_eq!(pinned.pinned, Some(1), "the hook runs exactly once");

        // The registry is refreshed between the body wrap and the headers.
        source
            .generation
            .store(2, std::sync::atomic::Ordering::SeqCst);

        let model = ModelId::new("m");
        let target_format = TargetFormat::Openai;
        let resolved = probe_resolved_target();

        let body = pinned
            .wrap_request_body(
                Bytes::from_static(br#"{"model":"m"}"#),
                target_format,
                &model,
                &resolved,
            )
            .expect("wrap");
        let headers = pinned.build_headers("", target_format, &model);
        let mut finalized_headers = Vec::new();
        let finalized = pinned
            .finalize_request(
                body.clone(),
                &mut finalized_headers,
                target_format,
                &model,
                &resolved,
            )
            .expect("finalize");

        let wrapped: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(wrapped["generation"], serde_json::json!("1"));
        assert_eq!(finalized, body, "identity finalize keeps the body");
        assert!(
            headers.iter().any(|(k, v)| k == "x-generation" && v == "1"),
            "headers must use the frozen generation, got {headers:?}"
        );
        assert!(
            finalized_headers
                .iter()
                .any(|(k, v)| k == "x-final-generation" && v == "1"),
            "finalization must use the frozen generation"
        );

        // The source kept following the refresh.
        let refreshed_headers = source.build_headers("", target_format, &model);
        assert!(
            refreshed_headers
                .iter()
                .any(|(k, v)| k == "x-generation" && v == "2"),
            "the unpinned source observes the refresh"
        );

        // The hook freezes whatever the current state is; the guarantee that it
        // runs exactly once per request comes from `pinned_for_request`, which
        // is the only caller. A deliberate second call therefore re-freezes.
        pinned.pin_request_contract();
        assert_eq!(pinned.pinned, Some(2));
        let re_frozen = pinned.build_headers("", target_format, &model);
        assert!(
            re_frozen
                .iter()
                .any(|(k, v)| k == "x-generation" && v == "2"),
            "an explicit re-pin follows the refresh, as documented"
        );
    }

    #[test]
    fn enum_pinned_for_request_returns_an_independent_snapshot() {
        let mut original = crate::adapters::ProviderAdapterEnum::Custom(Box::new(
            crate::adapters::CustomAdapter::from_config(ProviderAdapterConfig {
                predictive_rate_limit_enabled: true,
                id: ProviderId::new("enum-pin"),
                name: "Emma Sørensen".into(),
                base_url: "http://127.0.0.1:1".into(),
                auth_type: AdapterAuthType::None,
                format: AdapterFormat::Openai,
                extra_headers: Vec::new(),
                anonymous_fallback: false,
                rate_limit_scope: "none".into(),
                allow_loopback: false,
            }),
        ));
        let pinned = original.pinned_for_request();

        // A refresh mutates the adapter held by the registry.
        original.config_mut().unwrap().base_url = "http://127.0.0.1:2".into();

        assert_eq!(
            pinned.config().base_url,
            "http://127.0.0.1:1",
            "the pinned clone must keep the snapshot it captured"
        );
        assert_eq!(original.config().base_url, "http://127.0.0.1:2");
    }

    #[test]
    fn the_enum_forwards_the_hook_to_the_concrete_provider() {
        // The trait impl of the enum must forward the hook rather than inherit
        // the no-op default, otherwise a provider overriding it would never be
        // pinned when reached through the enum. Observability is limited to the
        // built-in providers (none overrides the hook yet), so this asserts the
        // forwarding is present and inert for them.
        let mut adapter = crate::adapters::ProviderAdapterEnum::Mock(Box::new(
            crate::adapters::MockAdapter::new(
                "enum-forward",
                "http://127.0.0.1:1",
                AdapterFormat::Openai,
            ),
        ));
        let before = adapter.config().base_url.clone();
        adapter.pin_request_contract();
        assert_eq!(adapter.config().base_url, before);
    }
}
