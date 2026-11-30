use crate::capabilities::ModelCapabilities;
use crate::ids::ModelId;
use crate::message::TargetFormat;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredModel {
    pub model_id: ModelId,
    pub display_name: Option<String>,
    pub target_format: TargetFormat,
    pub context_length: Option<i64>,
    pub max_output_tokens: Option<i64>,
    pub input_modalities: Option<Box<[String]>>,
    pub output_modalities: Option<Box<[String]>>,
    pub model_type: Option<String>,
    pub family: Option<String>,
    pub capabilities: Option<ModelCapabilities>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderMetadata {
    pub built_in: bool,
    pub deletable: bool,
    pub supports_quota: bool,
    pub quota_refresh_supported: bool,
    pub requires_oauth: bool,
    pub oauth_refresh_lead_seconds: Option<u64>,
}

impl ProviderMetadata {
    pub fn custom_default() -> Self {
        Self {
            built_in: false,
            deletable: true,
            supports_quota: false,
            quota_refresh_supported: false,
            requires_oauth: false,
            oauth_refresh_lead_seconds: None,
        }
    }
}

impl_string_enum! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "lowercase")]
    pub enum ProviderFormat {
        Openai => "openai",
        Anthropic => "anthropic",
        Mixed => "mixed",
        Gemini => "gemini",
        Responses => "responses",
        Atomesus => "atomesus",
        CommandCodeGo => "commandcodego",
        SystemOne => "systemone",
        Devin => "devin",
    }
    error: "provider format"
}

impl ProviderFormat {
    pub const ALL: &'static [Self] = &[
        Self::Openai,
        Self::Responses,
        Self::Anthropic,
        Self::Gemini,
        Self::Mixed,
        Self::SystemOne,
        Self::Atomesus,
        Self::CommandCodeGo,
        Self::Devin,
    ];

    /// Return the default target format for this provider format.
    #[inline]
    pub const fn default_target_format(&self) -> TargetFormat {
        match self {
            Self::Anthropic => TargetFormat::Anthropic,
            Self::Gemini => TargetFormat::Gemini,
            Self::Responses => TargetFormat::Responses,
            Self::Atomesus => TargetFormat::Atomesus,
            Self::CommandCodeGo => TargetFormat::CommandCodeGo,
            Self::SystemOne => TargetFormat::SystemOne,
            Self::Openai | Self::Mixed => TargetFormat::Openai,
            Self::Devin => TargetFormat::Devin,
        }
    }

    #[inline]
    pub const fn descriptor(&self) -> ProviderFormatDescriptor {
        match self {
            Self::Openai => ProviderFormatDescriptor {
                id: Self::Openai,
                name: Cow::Borrowed("OpenAI Chat Completions"),
                label: Cow::Borrowed("OpenAI Chat Completions (/v1/chat/completions)"),
                default_target_format: TargetFormat::Openai,
                description: Cow::Borrowed("OpenAI Chat Completions protocol"),
            },
            Self::Responses => ProviderFormatDescriptor {
                id: Self::Responses,
                name: Cow::Borrowed("OpenAI Responses"),
                label: Cow::Borrowed("OpenAI Responses (/v1/responses)"),
                default_target_format: TargetFormat::Responses,
                description: Cow::Borrowed("OpenAI Responses protocol"),
            },
            Self::Anthropic => ProviderFormatDescriptor {
                id: Self::Anthropic,
                name: Cow::Borrowed("Anthropic Messages"),
                label: Cow::Borrowed("Anthropic Messages (/v1/messages)"),
                default_target_format: TargetFormat::Anthropic,
                description: Cow::Borrowed("Anthropic Claude Messages protocol"),
            },
            Self::Gemini => ProviderFormatDescriptor {
                id: Self::Gemini,
                name: Cow::Borrowed("Google Gemini"),
                label: Cow::Borrowed("Google Gemini (generateContent)"),
                default_target_format: TargetFormat::Gemini,
                description: Cow::Borrowed("Google Gemini native API protocol"),
            },
            Self::Mixed => ProviderFormatDescriptor {
                id: Self::Mixed,
                name: Cow::Borrowed("Mixed"),
                label: Cow::Borrowed("Mixed (per-model target format)"),
                default_target_format: TargetFormat::Openai,
                description: Cow::Borrowed("Multi-protocol provider with model-level routing"),
            },
            Self::SystemOne => ProviderFormatDescriptor {
                id: Self::SystemOne,
                name: Cow::Borrowed("SystemOne Decision"),
                label: Cow::Borrowed("SystemOne (Decision / Fast Engine)"),
                default_target_format: TargetFormat::SystemOne,
                description: Cow::Borrowed("SystemOne fast decision engine protocol"),
            },
            Self::Atomesus => ProviderFormatDescriptor {
                id: Self::Atomesus,
                name: Cow::Borrowed("Atomesus"),
                label: Cow::Borrowed("Atomesus"),
                default_target_format: TargetFormat::Atomesus,
                description: Cow::Borrowed("Atomesus upstream protocol"),
            },
            Self::CommandCodeGo => ProviderFormatDescriptor {
                id: Self::CommandCodeGo,
                name: Cow::Borrowed("CommandCodeGo"),
                label: Cow::Borrowed("CommandCodeGo"),
                default_target_format: TargetFormat::CommandCodeGo,
                description: Cow::Borrowed("CommandCode Go bridge protocol"),
            },
            Self::Devin => ProviderFormatDescriptor {
                id: Self::Devin,
                name: Cow::Borrowed("Devin"),
                label: Cow::Borrowed("Devin (Connect-RPC)"),
                default_target_format: TargetFormat::Devin,
                description: Cow::Borrowed("Devin Connect-RPC protobuf protocol"),
            },
        }
    }

    pub fn all_descriptors() -> Vec<ProviderFormatDescriptor> {
        Self::ALL.iter().map(|fmt| fmt.descriptor()).collect()
    }
}

/// Detailed descriptor of a provider format for API introspection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderFormatDescriptor {
    pub id: ProviderFormat,
    pub name: Cow<'static, str>,
    pub label: Cow<'static, str>,
    pub default_target_format: TargetFormat,
    pub description: Cow<'static, str>,
}

/// Unified API metadata payload exposing introspectable formats.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FormatsMetadata {
    pub target_formats: Vec<crate::message::TargetFormatDescriptor>,
    pub provider_formats: Vec<ProviderFormatDescriptor>,
}

impl FormatsMetadata {
    pub fn current() -> Self {
        Self {
            target_formats: TargetFormat::all_descriptors(),
            provider_formats: ProviderFormat::all_descriptors(),
        }
    }
}

impl_string_enum! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "lowercase")]
    pub enum AuthType {
        Bearer => "bearer",
        XApiKey => "x-api-key",
        GoogApiKey => "goog-api-key",
        OAuth => "oauth",
        None => "none",
    }
    error: "auth_type"
}

impl_string_enum! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
    #[serde(rename_all = "lowercase")]
    pub enum RateLimitScope {
        #[default]
        Account => "account",
        Model => "model",
    }
    error: "rate_limit_scope"
}

pub const DEFAULT_PROXY_ROTATION_ERRORS: &str = "429,connect_error,timeout";

fn default_proxy_rotation_errors() -> Box<str> {
    DEFAULT_PROXY_ROTATION_ERRORS.into()
}

fn default_true() -> bool {
    true
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Provider {
    pub id: crate::ids::ProviderId,
    pub name: Box<str>,
    pub base_url: Box<str>,
    pub auth_type: AuthType,
    pub format: ProviderFormat,
    pub extra_headers_json: Option<Box<str>>,
    pub auto_activate_keyword: Option<Box<str>>,
    #[serde(default = "default_true")]
    pub active: bool,
    pub created_at: Box<str>,
    #[serde(default)]
    pub use_proxies: bool,
    #[serde(default)]
    pub current_proxy_id: Option<Box<str>>,
    #[serde(default = "default_proxy_rotation_errors")]
    pub proxy_rotation_errors: Box<str>,
    pub rate_limit_scope: RateLimitScope,
    #[serde(default)]
    pub notif_keyword_only: bool,
    #[serde(default = "default_proxy_rotation_mode")]
    pub proxy_rotation_mode: Box<str>,
    /// Whether a cached favicon BLOB exists for this provider.
    #[serde(default)]
    pub has_favicon: bool,
    /// When true with use_proxies enabled, initial requests use the direct host IP
    /// and only rotate to a proxy when a proxy rotation error occurs.
    #[serde(default)]
    pub direct_first: bool,
    /// Upstream streaming mode: "auto" (default), "streaming", "unary".
    #[serde(default = "default_stream_mode")]
    pub stream_mode: Box<str>,
    /// Upstream prompt cache TTL: "auto" (default), "5m", "1h", "12h".
    #[serde(default = "default_prompt_cache_ttl")]
    pub prompt_cache_ttl: Box<str>,
    /// Whether models missing from upstream discovery are pruned from DB.
    /// Default true. Disabled for volatile P2P sources.
    #[serde(default = "default_true")]
    pub prune_models: bool,
    /// Per-provider opt-in (audit H-3): when true, this provider's upstream
    /// may be a loopback address (local development backends). Every other
    /// provider keeps the SSRF loopback block, regardless of any process-wide
    /// configuration. There is deliberately no environment-variable escape
    /// hatch anymore.
    #[serde(default)]
    pub allow_loopback: bool,
    /// Per-provider rate-limit machinery switch (migration 000137): the
    /// predictive limiter and the account rate_limited_until parking. Default
    /// true; when false, this provider's accounts neither arm nor honor
    /// rate-limit cooldowns (resolve gate, evaluate/acquire, retry gate and
    /// the result-driven arm all bypass it).
    #[serde(default = "default_true")]
    pub predictive_rate_limit_enabled: bool,
    /// Per-provider upstream-error masking switch (migration 000138): any
    /// 4xx/5xx this provider's target answers is reduced to a generic class
    /// before it reaches the client (buyers never see the upstream's provider
    /// name, quota windows or retry detail). The real cause stays in usage,
    /// logs and traces. Default true.
    #[serde(default = "default_true")]
    pub sanitize_errors: bool,
}

impl std::fmt::Debug for Provider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Provider")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("base_url", &self.base_url)
            .field("auth_type", &self.auth_type)
            .field("format", &self.format)
            .field(
                "extra_headers_json",
                &self.extra_headers_json.as_ref().map(|_| "[REDACTED]"),
            )
            .field("auto_activate_keyword", &self.auto_activate_keyword)
            .field("active", &self.active)
            .field("created_at", &self.created_at)
            .field("use_proxies", &self.use_proxies)
            .field("current_proxy_id", &self.current_proxy_id)
            .field("proxy_rotation_errors", &self.proxy_rotation_errors)
            .field("rate_limit_scope", &self.rate_limit_scope)
            .field("notif_keyword_only", &self.notif_keyword_only)
            .field("proxy_rotation_mode", &self.proxy_rotation_mode)
            .field("has_favicon", &self.has_favicon)
            .field("direct_first", &self.direct_first)
            .field("stream_mode", &self.stream_mode)
            .field("prompt_cache_ttl", &self.prompt_cache_ttl)
            .field("prune_models", &self.prune_models)
            .field("allow_loopback", &self.allow_loopback)
            .field(
                "predictive_rate_limit_enabled",
                &self.predictive_rate_limit_enabled,
            )
            .field("sanitize_errors", &self.sanitize_errors)
            .finish()
    }
}

fn default_prompt_cache_ttl() -> Box<str> {
    "auto".into()
}

fn default_stream_mode() -> Box<str> {
    "auto".into()
}

fn default_proxy_rotation_mode() -> Box<str> {
    "global".into()
}

pub const VIRTUAL_COMBO_PROVIDER_ID: &str = "combo";

/// Inputs for creating a new provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NewProvider<'a> {
    pub id: &'a crate::ids::ProviderId,
    pub name: &'a str,
    pub base_url: &'a str,
    pub auth_type: AuthType,
    pub format: ProviderFormat,
    pub extra_headers_json: Option<&'a str>,
    pub auto_activate_keyword: Option<&'a str>,
    pub rate_limit_scope: RateLimitScope,
}

#[cfg(test)]
#[path = "../tests/unit/providers.rs"]
mod tests;
