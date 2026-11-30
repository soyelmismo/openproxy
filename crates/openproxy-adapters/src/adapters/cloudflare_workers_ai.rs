use super::{
    AdapterAuthType, AdapterFormat, Arc, CoreError, DiscoveredModel, ModelId, ProviderAdapter,
    ProviderAdapterConfig, ProviderId, Result, TargetFormat, UpstreamClient,
    build_discovered_model_full, fetch_openai_compatible_models_with_mapper,
};

// Cloudflare Workers AI

/// Adapter for <https://developers.cloudflare.com/workers-ai/>.
///
/// Workers AI is OpenAI-compatible on the wire but requires the
/// CloudFlare account ID in the URL path. The account ID is stored
/// in the account's `label` field and passed through
/// `build_chat_url_for_account`.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct CloudflareWorkersAIAdapter {
    config: ProviderAdapterConfig,
}

impl CloudflareWorkersAIAdapter {
    pub fn new() -> Self {
        Self {
            config: ProviderAdapterConfig {
                id: ProviderId::new("cloudflare-workers-ai"),
                name: "Cloudflare Workers AI".into(),
                anonymous_fallback: false,
                rate_limit_scope: "account".into(),
                allow_loopback: false,
                predictive_rate_limit_enabled: true,
                base_url: "https://api.cloudflare.com/client/v4/accounts".into(),
                auth_type: AdapterAuthType::Bearer,
                format: AdapterFormat::Openai,
                extra_headers: vec![],
            },
        }
    }
}

crate::adapters::derive_default_from_new!(CloudflareWorkersAIAdapter);

impl ProviderAdapter for CloudflareWorkersAIAdapter {
    crate::adapters::impl_adapter_config!();

    fn build_chat_url(&self, _target_format: TargetFormat, _model: &ModelId) -> String {
        // Cloudflare's URL template needs the account label, so the label-less
        // path returns a descriptive sentinel rather than a plausible URL.
        //
        // The chat path goes through `build_chat_url_for_account` (see
        // `Pipeline::execute_single`). Reaching this method means the account
        // never resolved.
        format!(
            "{}/MISSING_ACCOUNT_LABEL_USE_build_chat_url_for_account/ai/v1/chat/completions",
            self.config.base_url
        )
    }

    fn build_chat_url_for_account(
        &self,
        _target_format: TargetFormat,
        _model: &ModelId,
        account_label: &str,
    ) -> String {
        // Sanitize the account label to prevent path traversal — strip
        // "/" and "." characters that could alter the URL structure.
        let safe_label =
            crate::adapters::traits::sanitize_url_path_segment(account_label).replace('.', "");
        format!(
            "{}/{}/ai/v1/chat/completions",
            self.config.base_url, safe_label
        )
    }

    fn models_url(&self) -> Option<String> {
        // Label-less path returns None (no models URL without account_id).
        None
    }

    fn models_url_for_account(&self, account_label: &str) -> Option<String> {
        // B1 (Bug 2): mirror the `fetch_models_for_account` validation.
        // An empty label would build a URL with a double slash
        // (`accounts//ai/models/search`) — return `None` so callers
        // that probe the URL without fetching (e.g. debug diagnostics)
        // also see the missing-label condition. The actual fetch path
        // returns a `Validation` error for the same case.
        if account_label.trim().is_empty() {
            return None;
        }
        // Sanitize the account label to prevent path traversal.
        let safe_label =
            crate::adapters::traits::sanitize_url_path_segment(account_label).replace('.', "");
        if safe_label.is_empty() {
            return None;
        }
        Some(format!(
            "{}/{}/ai/models/search",
            self.config.base_url, safe_label
        ))
    }

    fn fetch_models(
        &self,
        _upstream_client: &Arc<UpstreamClient>,
        _api_key: &str,
    ) -> impl std::future::Future<Output = Result<Vec<DiscoveredModel>>> + Send {
        std::future::ready(Err(CoreError::Internal(
            "cloudflare-workers-ai: use fetch_models_for_account".into(),
        )))
    }

    async fn fetch_models_for_account(
        &self,
        upstream_client: &Arc<UpstreamClient>,
        api_key: &str,
        account_label: &str,
    ) -> Result<Vec<DiscoveredModel>> {
        // B1 (Bug 2): validate the label is non-empty BEFORE building
        // the URL. An empty `account_label` would produce a URL like
        // `https://api.cloudflare.com/client/v4/accounts//ai/models/search`
        // (note the double slash) which Cloudflare answers with a
        // confusing 404 — the operator sees "upstream connection error:
        // status 404" with no hint that the account label is missing.
        // Returning a `Validation` error here surfaces the actual root
        // cause in the WARN log + the dashboard's Debug Logs view.
        let Some(url) = self.models_url_for_account(account_label) else {
            return Err(CoreError::Validation(
                "cloudflare-workers-ai: account label is empty — \
                 set the account's `label` field to the Cloudflare account ID"
                    .into(),
            ));
        };
        let auth = crate::upstream::format_bearer(api_key);
        fetch_openai_compatible_models_with_mapper(
            &url,
            upstream_client,
            &[("Authorization", &auth)],
            "result",
            "cloudflare",
            self.config().allow_loopback,
            |raw| {
                let name = raw.get("name")?.as_str()?;
                let max_tokens = raw
                    .get("max_total_tokens")
                    .and_then(serde_json::Value::as_i64);
                Some(build_discovered_model_full(
                    name.to_string(),
                    Some(name.to_string()),
                    TargetFormat::Openai,
                    max_tokens,
                    max_tokens,
                ))
            },
        )
        .await
    }

    fn normalize_openai_request(&self, view: &mut openproxy_types::OpenAIRequestView) {
        // CloudFlare Workers AI OpenAI-compatible endpoint is stricter
        // than OpenAI: it rejects null optional fields, rejects
        // unsupported fields like `temperature` (even as a number),
        // and requires `content` to be a plain string, not a
        // multipart array.

        view.temperature = None;
        clean_extra_fields(&mut view.extra);
        flatten_multipart_messages(&mut view.messages);
    }
}

fn clean_extra_fields(extra: &mut std::borrow::Cow<serde_json::Map<String, serde_json::Value>>) {
    let has_nulls = extra.values().any(serde_json::Value::is_null);
    let has_disabled = extra.contains_key("disabled");
    if has_nulls || has_disabled {
        let extra_mut = extra.to_mut();
        extra_mut.remove("disabled");
        extra_mut.retain(|_, v| !v.is_null());
    }
}

fn extract_first_text_part(parts: &[serde_json::Value]) -> String {
    parts
        .iter()
        .find_map(|part| {
            part.get("text")
                .and_then(|t| t.as_str())
                .or_else(|| part.get("content").and_then(|c| c.as_str()))
        })
        .unwrap_or("")
        .to_string()
}

fn flatten_multipart_messages(messages: &mut std::borrow::Cow<[openproxy_types::OpenAIMessage]>) {
    let needs_flattening = messages
        .iter()
        .any(|msg| matches!(msg.content, Some(serde_json::Value::Array(_))));
    if needs_flattening {
        let messages_mut = messages.to_mut();
        for msg in messages_mut.iter_mut() {
            if let Some(serde_json::Value::Array(parts)) = &msg.content {
                msg.content = Some(serde_json::Value::String(extract_first_text_part(parts)));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openproxy_types::{OpenAIMessage, OpenAIRequestView};
    use serde_json::json;

    #[test]
    fn test_normalize_openai_request() {
        let adapter = CloudflareWorkersAIAdapter::new();
        let mut extra_map = serde_json::Map::new();
        extra_map.insert("extra_null".to_string(), serde_json::Value::Null);
        extra_map.insert("extra_valid".to_string(), json!(1));

        let stop = None;
        let tool_choice = None;
        let user = None;

        let mut view = OpenAIRequestView {
            model: "test-model",
            messages: std::borrow::Cow::Owned(vec![OpenAIMessage {
                role: "user".into(),
                content: Some(json!([{"type": "text", "text": "hello"}])),
                name: None,
                tool_call_id: None,
                tool_calls: None,
                extra: serde_json::Map::default(),
            }]),
            temperature: Some(0.7),
            max_tokens: None,
            top_p: None,
            stop: &stop,
            tools: None,
            tool_choice: &tool_choice,
            top_k: None,
            user: &user,
            extra: std::borrow::Cow::Owned(extra_map),
            stream: false,
        };

        adapter.normalize_openai_request(&mut view);

        assert_eq!(view.temperature, None);
        assert!(!view.extra.contains_key("extra_null"));
        assert!(view.extra.contains_key("extra_valid"));
        assert_eq!(view.messages[0].content, Some(json!("hello")));
    }

    #[test]
    fn test_cloudflare_urls_for_account() {
        let adapter = CloudflareWorkersAIAdapter::new();
        let model = ModelId::new("test-model");

        // Normal label
        let chat_url =
            adapter.build_chat_url_for_account(TargetFormat::Openai, &model, "my-account");
        assert_eq!(
            chat_url,
            "https://api.cloudflare.com/client/v4/accounts/my-account/ai/v1/chat/completions"
        );

        let models_url = adapter.models_url_for_account("my-account").unwrap();
        assert_eq!(
            models_url,
            "https://api.cloudflare.com/client/v4/accounts/my-account/ai/models/search"
        );

        // Label with slashes
        let chat_url_slashes =
            adapter.build_chat_url_for_account(TargetFormat::Openai, &model, "my/account");
        assert_eq!(
            chat_url_slashes,
            "https://api.cloudflare.com/client/v4/accounts/myaccount/ai/v1/chat/completions"
        );

        let models_url_slashes = adapter.models_url_for_account("my/account").unwrap();
        assert_eq!(
            models_url_slashes,
            "https://api.cloudflare.com/client/v4/accounts/myaccount/ai/models/search"
        );

        // Label with dots
        let chat_url_dots =
            adapter.build_chat_url_for_account(TargetFormat::Openai, &model, "../account");
        assert_eq!(
            chat_url_dots,
            "https://api.cloudflare.com/client/v4/accounts/account/ai/v1/chat/completions"
        );

        let models_url_dots = adapter.models_url_for_account("../account").unwrap();
        assert_eq!(
            models_url_dots,
            "https://api.cloudflare.com/client/v4/accounts/account/ai/models/search"
        );

        // Empty label
        assert_eq!(adapter.models_url_for_account(""), None);
        assert_eq!(adapter.models_url_for_account("   "), None);
    }

    #[test]
    fn test_cloudflare_build_chat_url_and_disabled_extra_fields() {
        let adapter = CloudflareWorkersAIAdapter::new();
        let model = ModelId::new("test-model");

        let label_less_url = adapter.build_chat_url(TargetFormat::Openai, &model);
        assert!(label_less_url.contains("MISSING_ACCOUNT_LABEL_USE_build_chat_url_for_account"));

        let mut extra_map = serde_json::Map::new();
        extra_map.insert("disabled".to_string(), json!(true));
        extra_map.insert("other".to_string(), json!("value"));

        let stop = None;
        let tool_choice = None;
        let user = None;

        let mut view = OpenAIRequestView {
            model: "test-model",
            messages: std::borrow::Cow::Owned(vec![]),
            temperature: Some(0.5),
            max_tokens: None,
            top_p: None,
            stop: &stop,
            tools: None,
            tool_choice: &tool_choice,
            top_k: None,
            user: &user,
            extra: std::borrow::Cow::Owned(extra_map),
            stream: false,
        };

        adapter.normalize_openai_request(&mut view);
        assert!(!view.extra.contains_key("disabled"));
        assert!(view.extra.contains_key("other"));
    }

    #[tokio::test]
    async fn test_fetch_models_for_account_empty_label_validation_error() {
        let adapter = CloudflareWorkersAIAdapter::new();
        let client = Arc::new(UpstreamClient::new());

        let err = adapter
            .fetch_models_for_account(&client, "api-key", "   ")
            .await
            .expect_err("should fail with validation error for empty label");

        match err {
            CoreError::Validation(msg) => {
                assert!(msg.contains("account label is empty"));
            }
            _ => panic!("Expected CoreError::Validation, got {err:?}"),
        }
    }

    #[tokio::test]
    async fn test_fetch_models_for_account_rejects_traversal_only_label() {
        let adapter = CloudflareWorkersAIAdapter::new();
        assert_eq!(adapter.models_url_for_account("../.."), None);

        let client = Arc::new(UpstreamClient::new());
        let err = adapter
            .fetch_models_for_account(&client, "api-key", "../..")
            .await
            .expect_err("traversal-only label must fail validation");
        assert!(matches!(err, CoreError::Validation(_)));
    }
}
