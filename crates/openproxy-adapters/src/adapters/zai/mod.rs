//! Z.ai provider adapter for ZCode, Coding Plan and AutoClaw.

pub mod api_key;
mod autoclaw_catalog;
mod autoclaw_wire;
pub mod md5;
pub mod models;
pub mod quota;
pub mod routing;
pub mod routing_refresh;

pub use api_key::*;
use autoclaw_catalog::{autoclaw_catalog_newer_than_wallet, autoclaw_managed_model_ids};
pub use models::*;
pub use quota::autoclaw::{AutoclawCheckinResult, perform_autoclaw_checkin, today_utc};
pub use quota::*;
pub use routing::*;
pub use routing_refresh::*;

use super::{
    AdapterAuthType, AdapterFormat, Arc, DiscoveredModel, ModelId, ProviderAdapterConfig,
    ProviderId, Result, TargetFormat, UpstreamClient,
};
use crate::adapters::ProviderAdapter;
use openproxy_types::AccountQuota;
use serde::{Deserialize, Serialize};

pub const ZAI_APP_VERSION: &str = "3.14.0";
pub const ZAI_DEFAULT_BASE_URL: &str = "https://api.z.ai/api/anthropic";
pub const ZAI_BUSINESS_LOGIN_URL: &str = "https://api.z.ai/api/auth/z/login";
pub const ZAI_SUBSCRIPTION_LIST_URL: &str = "https://api.z.ai/api/biz/subscription/list";
pub const ZAI_QUOTA_LIMIT_URL: &str = "https://api.z.ai/api/monitor/usage/quota/limit";
pub const ZAI_ANTHROPIC_VERSION: &str = "2023-06-01";
pub const AUTOCLAW_APP_ID: &str = "100003";
pub const AUTOCLAW_APP_KEY: &str = "38d2391985e2369a5fb8227d8e6cd5e5";

/// Compute the AutoClaw `X-Auth-Sign` MD5 hex signature for `now_secs` using
/// [`AUTOCLAW_APP_ID`] and [`AUTOCLAW_APP_KEY`].
#[must_use]
pub fn autoclaw_auth_sign(now_secs: i64) -> String {
    autoclaw_auth_sign_with_key(&now_secs.to_string(), AUTOCLAW_APP_KEY)
}

/// Compute the AutoClaw `X-Auth-Sign` MD5 hex signature for an arbitrary
/// timestamp string (seconds or milliseconds) and app key.
#[must_use]
pub fn autoclaw_auth_sign_with_key(timestamp: &str, app_key: &str) -> String {
    md5::md5_hex(format!("{AUTOCLAW_APP_ID}&{timestamp}&{app_key}"))
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ZaiAdapter {
    pub(crate) config: ProviderAdapterConfig,
}

impl ZaiAdapter {
    pub fn new() -> Self {
        Self {
            config: ProviderAdapterConfig {
                id: ProviderId::new("zai"),
                name: "Z.ai (ZCode)".into(),
                anonymous_fallback: false,
                rate_limit_scope: "account".into(),
                allow_loopback: false,
                predictive_rate_limit_enabled: true,
                base_url: ZAI_DEFAULT_BASE_URL.into(),
                auth_type: AdapterAuthType::OAuth,
                format: AdapterFormat::Anthropic,
                extra_headers: vec![],
            },
        }
    }

    pub fn with_base_url(base_url: impl Into<String>) -> Self {
        let mut adapter = Self::new();
        adapter.config.base_url = base_url.into();
        adapter
    }
}

crate::adapters::derive_default_from_new!(ZaiAdapter);

impl ProviderAdapter for ZaiAdapter {
    crate::adapters::impl_adapter_config!();

    fn models_dev_canonical_ids(&self) -> &'static [&'static str] {
        &["zai", "zcode", "z.ai"]
    }

    fn metadata(&self) -> openproxy_types::ProviderMetadata {
        let mut meta = openproxy_types::ProviderMetadata::custom_default();
        meta.built_in = true;
        meta.deletable = false;
        meta.supports_quota = true;
        meta.quota_refresh_supported = true;
        meta.requires_oauth = true;
        meta
    }

    fn build_chat_url(&self, _target_format: TargetFormat, _model: &ModelId) -> String {
        routing::messages_url(&self.config.base_url)
    }

    fn build_headers(
        &self,
        api_key: &str,
        _target_format: TargetFormat,
        _model: &ModelId,
    ) -> Vec<(String, String)> {
        let mut headers = Vec::with_capacity(5 + self.config.extra_headers.len());
        let token = api_key.trim();
        let token = token.strip_prefix("Bearer ").unwrap_or(token);
        if !token.is_empty() {
            headers.push(("x-api-key".into(), token.to_string()));
            headers.push(crate::upstream::bearer_auth_header(token));
        }
        headers.push(("anthropic-version".into(), ZAI_ANTHROPIC_VERSION.into()));
        headers.push(("Content-Type".into(), "application/json".into()));
        headers.push(("User-Agent".into(), "ZCode/1.0.0".into()));
        headers.extend(self.config.extra_headers.iter().cloned());
        headers
    }

    fn models_url(&self) -> Option<String> {
        None
    }

    async fn fetch_models(
        &self,
        upstream_client: &Arc<UpstreamClient>,
        api_key: &str,
    ) -> Result<Vec<DiscoveredModel>> {
        autoclaw_catalog::discover(upstream_client, api_key).await
    }

    async fn fetch_quota_with_proxy(
        &self,
        upstream_client: &Arc<UpstreamClient>,
        api_key: &str,
        access_token: Option<&str>,
        provider_specific: Option<&str>,
        proxy_url: Option<&str>,
    ) -> Option<Result<AccountQuota>> {
        Some(
            fetch_zai_quota_unified(
                upstream_client,
                api_key,
                access_token,
                provider_specific,
                proxy_url,
            )
            .await,
        )
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/adapters__zai__tests.rs"]
mod tests;
