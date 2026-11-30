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
mod tests {
    use super::*;

    #[test]
    fn test_provider_format_as_str() {
        assert_eq!(ProviderFormat::Openai.as_str(), "openai");
        assert_eq!(ProviderFormat::Anthropic.as_str(), "anthropic");
        assert_eq!(ProviderFormat::Mixed.as_str(), "mixed");
        assert_eq!(ProviderFormat::Gemini.as_str(), "gemini");
        assert_eq!(ProviderFormat::Responses.as_str(), "responses");
        assert_eq!(ProviderFormat::Atomesus.as_str(), "atomesus");
        assert_eq!(ProviderFormat::CommandCodeGo.as_str(), "commandcodego");
    }

    #[test]
    fn test_provider_format_parse() {
        assert_eq!(
            ProviderFormat::parse("openai").unwrap(),
            ProviderFormat::Openai
        );
        assert_eq!(
            ProviderFormat::parse("anthropic").unwrap(),
            ProviderFormat::Anthropic
        );
        assert_eq!(
            ProviderFormat::parse("mixed").unwrap(),
            ProviderFormat::Mixed
        );
        assert_eq!(
            ProviderFormat::parse("gemini").unwrap(),
            ProviderFormat::Gemini
        );
        assert_eq!(
            ProviderFormat::parse("responses").unwrap(),
            ProviderFormat::Responses
        );
        assert_eq!(
            ProviderFormat::parse("atomesus").unwrap(),
            ProviderFormat::Atomesus
        );
        assert_eq!(
            ProviderFormat::parse("commandcodego").unwrap(),
            ProviderFormat::CommandCodeGo
        );

        assert!(ProviderFormat::parse("invalid").is_err());
        assert_eq!(
            ProviderFormat::parse("invalid").unwrap_err(),
            "invalid provider format: invalid"
        );
    }

    #[test]
    fn test_provider_format_default_target_format() {
        assert_eq!(
            ProviderFormat::Openai.default_target_format(),
            TargetFormat::Openai
        );
        assert_eq!(
            ProviderFormat::Anthropic.default_target_format(),
            TargetFormat::Anthropic
        );
        assert_eq!(
            ProviderFormat::Gemini.default_target_format(),
            TargetFormat::Gemini
        );
        assert_eq!(
            ProviderFormat::Responses.default_target_format(),
            TargetFormat::Responses
        );
        assert_eq!(
            ProviderFormat::Atomesus.default_target_format(),
            TargetFormat::Atomesus
        );
        assert_eq!(
            ProviderFormat::CommandCodeGo.default_target_format(),
            TargetFormat::CommandCodeGo
        );
        assert_eq!(
            ProviderFormat::Mixed.default_target_format(),
            TargetFormat::Openai
        );
    }

    #[test]
    fn test_auth_type_as_str() {
        assert_eq!(AuthType::Bearer.as_str(), "bearer");
        assert_eq!(AuthType::XApiKey.as_str(), "x-api-key");
        assert_eq!(AuthType::GoogApiKey.as_str(), "goog-api-key");
        assert_eq!(AuthType::OAuth.as_str(), "oauth");
        assert_eq!(AuthType::None.as_str(), "none");
    }

    #[test]
    fn test_rate_limit_scope_parse() {
        assert_eq!(
            RateLimitScope::parse("account").unwrap(),
            RateLimitScope::Account
        );
        assert_eq!(
            RateLimitScope::parse("model").unwrap(),
            RateLimitScope::Model
        );
        assert!(RateLimitScope::parse("invalid").is_err());
    }

    #[test]
    fn test_rate_limit_scope_as_str() {
        assert_eq!(RateLimitScope::Account.as_str(), "account");
        assert_eq!(RateLimitScope::Model.as_str(), "model");
    }

    #[test]
    fn test_auth_type_parse() {
        assert_eq!(AuthType::parse("bearer").unwrap(), AuthType::Bearer);
        assert_eq!(AuthType::parse("x-api-key").unwrap(), AuthType::XApiKey);
        assert_eq!(
            AuthType::parse("goog-api-key").unwrap(),
            AuthType::GoogApiKey
        );
        assert_eq!(AuthType::parse("oauth").unwrap(), AuthType::OAuth);
        assert_eq!(AuthType::parse("none").unwrap(), AuthType::None);

        assert!(AuthType::parse("invalid").is_err());
        assert_eq!(
            AuthType::parse("invalid").unwrap_err(),
            "invalid auth_type: invalid"
        );
    }

    #[test]
    fn test_provider_struct_has_favicon_zero_heap_overhead() {
        let json_with_fav = r#"{
            "id": "prov1",
            "name": "Provider 1",
            "base_url": "https://p1.example.com",
            "auth_type": "bearer",
            "format": "openai",
            "active": true,
            "created_at": "2026-01-01T00:00:00Z",
            "rate_limit_scope": "account",
            "has_favicon": true
        }"#;

        let p: Provider =
            serde_json::from_str(json_with_fav).expect("deserialize with has_favicon");
        assert!(p.has_favicon);

        // Verify legacy JSON containing favicon_base64 is accepted but ignored, defaulting has_favicon to false
        let legacy_json = r#"{
            "id": "prov2",
            "name": "Provider 2",
            "base_url": "https://p2.example.com",
            "auth_type": "bearer",
            "format": "openai",
            "created_at": "2026-01-01T00:00:00Z",
            "rate_limit_scope": "account",
            "favicon_base64": "data:image/x-icon;base64,AAABAAEAICAAAAAAAACoCAAAFgAAACgAAAAg..."
        }"#;

        let p2: Provider = serde_json::from_str(legacy_json).expect("deserialize legacy json");
        assert!(!p2.has_favicon);

        assert_eq!(std::mem::size_of_val(&p.has_favicon), 1);

        let serialized = serde_json::to_string(&p).expect("serialize provider");
        assert!(serialized.contains(r#""has_favicon":true"#));
        assert!(!serialized.contains("favicon_base64"));
    }

    #[test]
    fn test_formats_metadata_and_descriptors() {
        let meta = FormatsMetadata::current();
        assert_eq!(meta.target_formats.len(), TargetFormat::ALL.len());
        assert_eq!(meta.provider_formats.len(), ProviderFormat::ALL.len());

        let openai_tf = meta
            .target_formats
            .iter()
            .find(|d| d.id == TargetFormat::Openai)
            .expect("openai target format");
        assert_eq!(openai_tf.endpoint.as_deref(), Some("/v1/chat/completions"));

        let responses_tf = meta
            .target_formats
            .iter()
            .find(|d| d.id == TargetFormat::Responses)
            .expect("responses target format");
        assert_eq!(responses_tf.endpoint.as_deref(), Some("/v1/responses"));

        let mixed_pf = meta
            .provider_formats
            .iter()
            .find(|d| d.id == ProviderFormat::Mixed)
            .expect("mixed provider format");
        assert_eq!(mixed_pf.default_target_format, TargetFormat::Openai);
    }

    #[test]
    fn test_provider_metadata_custom_default_and_serde() {
        let meta = ProviderMetadata::custom_default();
        assert!(!meta.built_in);
        assert!(meta.deletable);
        assert!(!meta.supports_quota);
        assert!(!meta.quota_refresh_supported);
        assert!(!meta.requires_oauth);
        assert_eq!(meta.oauth_refresh_lead_seconds, None);

        let json_str = serde_json::to_string(&meta).expect("serialize ProviderMetadata");
        let deserialized: ProviderMetadata =
            serde_json::from_str(&json_str).expect("deserialize ProviderMetadata");

        assert_eq!(deserialized.built_in, meta.built_in);
        assert_eq!(deserialized.deletable, meta.deletable);
        assert_eq!(deserialized.supports_quota, meta.supports_quota);
        assert_eq!(
            deserialized.quota_refresh_supported,
            meta.quota_refresh_supported
        );
        assert_eq!(deserialized.requires_oauth, meta.requires_oauth);
        assert_eq!(
            deserialized.oauth_refresh_lead_seconds,
            meta.oauth_refresh_lead_seconds
        );
    }
}
