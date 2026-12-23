//! River adapter (River AI hosted models, signed in with a River account).
//!
//! River serves its models through three wire APIs rooted at
//! `https://services.river.ai/river-pilot/v1` (`/responses`, `/messages`, and
//! Gemini's `interactions` under `/v1beta`). OpenProxy routes Responses and
//! Anthropic requests on this adapter; per-model `owned_by` decides which
//! dialect a discovered model speaks.

use super::traits::{resolve_target_format, target_format_path};
use super::{
    AdapterAuthType, AdapterFormat, Arc, DiscoveredModel, ModelId, ProviderAdapter,
    ProviderAdapterConfig, ProviderId, Result, TargetFormat, UpstreamClient,
};
use openproxy_types::ResultExt;

pub const RIVER_DEFAULT_BASE_URL: &str = "https://services.river.ai/river-pilot/v1";

/// Anthropic `/messages` refuses requests without this header (HTTP 400).
pub const RIVER_ANTHROPIC_VERSION: &str = "2023-06-01";

/// The User-Agent the official River Pilot build sends to River's service
/// (`river-pilot/<build id>`). River's launch offer is only for traffic from
/// River Pilot, so OpenProxy presents the same client. Defaults to the build
/// published on 2026-12-23; override with `OPENPROXY_RIVER_USER_AGENT` when
/// River ships a newer build.
pub const RIVER_DEFAULT_USER_AGENT: &str = "river-pilot/261223-df52972a";

pub fn river_user_agent() -> String {
    std::env::var("OPENPROXY_RIVER_USER_AGENT")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| RIVER_DEFAULT_USER_AGENT.to_string())
}

/// Models River's launch offer advertises (`/v1/offer`). Kept static so the
/// catalog shows them before the first authenticated `/models` listing.
pub const RIVER_STATIC_MODELS: &[(&str, &str)] = &[
    ("moonshotai/Kimi-K3.1-Pro", "Kimi 3.1 Pro"),
    (
        "deepseek-ai/DeepSeek-V4.1-Flash-1214",
        "DeepSeek V4.1 Flash 1214",
    ),
];

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct RiverAdapter {
    config: ProviderAdapterConfig,
}

impl RiverAdapter {
    pub fn new() -> Self {
        Self {
            config: ProviderAdapterConfig {
                id: ProviderId::new("river-pilot"),
                name: "River".into(),
                anonymous_fallback: false,
                rate_limit_scope: "account".into(),
                allow_loopback: false,
                predictive_rate_limit_enabled: true,
                base_url: RIVER_DEFAULT_BASE_URL.into(),
                auth_type: AdapterAuthType::OAuth,
                format: AdapterFormat::Mixed,
                extra_headers: vec![],
            },
        }
    }

    pub fn with_base_url(base_url: impl Into<String>) -> Self {
        let mut adapter = Self::new();
        adapter.config.base_url = base_url.into().trim_end_matches('/').to_string();
        adapter
    }
}

crate::adapters::derive_default_from_new!(RiverAdapter);

pub fn river_static_models() -> Vec<DiscoveredModel> {
    RIVER_STATIC_MODELS
        .iter()
        .map(|(id, name)| {
            let mut model = super::discovery::build_discovered_model_with(
                (*id).to_string(),
                TargetFormat::Responses,
            );
            model.display_name = Some((*name).to_string());
            model
        })
        .collect()
}

/// River names the owning family per model (`anthropic`, `gemini`, `meta`, ...).
/// The provider serves each through a different wire API, so the family picks
/// the target format: Anthropic models use `/messages` and every other family
/// uses `/responses`. Gemini models are served only through the Interactions
/// API (`/v1beta/interactions`), which OpenProxy does not speak, so discovery
/// skips them instead of routing them to a wire path River will refuse.
fn river_target_format(owned_by: Option<&str>) -> Option<TargetFormat> {
    match owned_by.map(str::to_ascii_lowercase).as_deref() {
        Some("anthropic") => Some(TargetFormat::Anthropic),
        Some("gemini" | "google") => None,
        _ => Some(TargetFormat::Responses),
    }
}

/// River refusals are shaped `{"error": {"code", "message", "retryable"}}`.
/// The code decides whether retrying can help: `sharing_required`,
/// `terms_required` and `not_allowed` need the user to act on the account,
/// and `quota_exhausted` means the plan's allowance is spent.
pub fn parse_river_error_code(body: &str) -> Option<String> {
    let val: serde_json::Value = serde_json::from_str(body).ok()?;
    let code = val.get("error")?.get("code")?.as_str()?.trim();
    if code.is_empty() {
        return None;
    }
    Some(code.to_ascii_lowercase())
}

#[derive(serde::Deserialize)]
struct RiverModelEntry {
    id: String,
    #[serde(default)]
    owned_by: Option<String>,
}

impl ProviderAdapter for RiverAdapter {
    crate::adapters::impl_adapter_config!();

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

    fn build_chat_url(&self, target_format: TargetFormat, _model: &ModelId) -> String {
        let eff_format = resolve_target_format(self.format(), target_format);
        format!(
            "{}{}",
            self.config.base_url.trim_end_matches('/'),
            target_format_path(eff_format)
        )
    }

    fn build_headers(
        &self,
        api_key: &str,
        target_format: TargetFormat,
        _model: &ModelId,
    ) -> Vec<(String, String)> {
        let mut headers = Vec::with_capacity(3 + self.config.extra_headers.len());
        if let Some(auth) = self.build_auth_header(api_key) {
            headers.push(auth);
        }
        headers.push(("Content-Type".into(), "application/json".into()));
        headers.push(("User-Agent".into(), river_user_agent()));
        if resolve_target_format(self.format(), target_format) == TargetFormat::Anthropic {
            headers.push(("anthropic-version".into(), RIVER_ANTHROPIC_VERSION.into()));
        }
        headers.extend(self.config.extra_headers.iter().cloned());
        headers
    }

    fn build_auth_header(&self, access_token: &str) -> Option<(String, String)> {
        let token = access_token.trim();
        let token = token.strip_prefix("Bearer ").unwrap_or(token);
        if token.is_empty() {
            return None;
        }
        Some(crate::upstream::bearer_auth_header(token))
    }

    fn models_url(&self) -> Option<String> {
        Some(format!(
            "{}/models",
            self.config.base_url.trim_end_matches('/')
        ))
    }

    async fn fetch_models(
        &self,
        upstream_client: &Arc<UpstreamClient>,
        api_key: &str,
    ) -> Result<Vec<DiscoveredModel>> {
        let url = self.models_url().ok_or_else(|| {
            openproxy_types::error::CoreError::Internal("river: models_url is None".into())
        })?;
        let token = api_key.trim();
        let token = token.strip_prefix("Bearer ").unwrap_or(token);
        let auth = crate::upstream::format_bearer(token);
        let user_agent = river_user_agent();
        super::discovery::fetch_openai_compatible_models_with_mapper(
            &url,
            upstream_client,
            &[("Authorization", &auth), ("User-Agent", &user_agent)],
            "data",
            "river-pilot",
            self.config.allow_loopback,
            |m| {
                let entry: RiverModelEntry = serde::Deserialize::deserialize(m).ok()?;
                if entry.id.trim().is_empty() {
                    return None;
                }
                let target_format = river_target_format(entry.owned_by.as_deref())?;
                Some(super::discovery::build_discovered_model_with(
                    entry.id,
                    target_format,
                ))
            },
        )
        .await
        .ctx_parse("river-pilot /models")
    }
}

#[cfg(test)]
#[path = "../../tests/unit/adapters__river.rs"]
mod tests;
