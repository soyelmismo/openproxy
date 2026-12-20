use serde::{Deserialize, Serialize};

mod credits;

pub use self::credits::{
    CreditsConfig, CreditsRpcFallback, MAX_BLOCK_CHUNK, MAX_PAYMENT_TOLERANCE_UNITS,
};

impl_string_enum! {
    #[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
    #[serde(rename_all = "snake_case")]
    pub enum CompressionMode {
        #[default]
        Off => "off",
        Lite => "lite",
        Rtk => "rtk",
        LiteRtk => "lite_rtk",
    }
    error: "compression_mode"
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerConfig {
    pub bind: String,
    /// Separate administration listener; absent preserves the single-port layout.
    #[serde(default)]
    pub admin_bind: Option<String>,
    pub request_max_body_bytes: usize,
    #[serde(default = "default_rate_limit_requests")]
    pub rate_limit_requests_per_minute: u32,
    /// DEPRECATED and ignored since 2026-11-11: the anonymous first-boot
    /// window was the only path that could produce unattributed (keyless)
    /// pipeline runs. Kept for config compatibility; every /v1 request now
    /// requires an api key (bootstrap key covers first-boot operator access).
    #[serde(default = "default_allow_anonymous")]
    pub allow_anonymous: bool,
    #[serde(default)]
    pub trusted_proxies: Vec<String>,
    /// Prepaid credits (top-up with on-chain USDC, expiring balance).
    /// Absent or `watch: false` disables the on-chain watcher; the REST
    /// surface reports `disabled`.
    #[serde(default)]
    pub credits: Option<CreditsConfig>,
}

fn default_rate_limit_requests() -> u32 {
    1000
}

fn default_allow_anonymous() -> bool {
    false
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            // Security (OP-04): loopback by default. The binary speaks plain
            // HTTP only (no TLS support), so binding a public interface out of
            // the box would expose every credential — including admin Bearer
            // tokens — in cleartext. Deployments that need to expose the port
            // must set an explicit `server.bind` and put a TLS-terminating
            // reverse proxy in front (see the startup warning in main.rs).
            bind: "127.0.0.1:8787".into(),
            admin_bind: None,
            // Default preserved from the previously enforced hardcode (the
            // setting used to be dead); operators can lower it per deployment
            // now that it is actually wired into the enforced limits (OP-14).
            request_max_body_bytes: 32 * 1024 * 1024,
            rate_limit_requests_per_minute: 1000,
            allow_anonymous: false,
            trusted_proxies: Vec::new(),
            credits: None,
        }
    }
}

impl_string_enum! {
    /// SQLite synchronous pragma mode.
    ///
    /// Controls the aggressiveness of SQLite syncing transactions to disk via fsync.
    /// Default is `Full` for crash safety and journal durability.
    ///
    /// Durability note: `Full` depends on the underlying filesystem and hardware honoring
    /// flush/fsync requests; it does not grant absolute immunity to power loss.
    #[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
    #[serde(rename_all = "snake_case")]
    pub enum SqliteSynchronous {
        #[default]
        #[serde(alias = "FULL", alias = "Full")]
        Full => "full" | "FULL" | "Full",
        #[serde(alias = "NORMAL", alias = "Normal")]
        Normal => "normal" | "NORMAL" | "Normal",
    }
    error: "sqlite_synchronous"
}

impl SqliteSynchronous {
    /// PRAGMA synchronous value expected by SQLite SQL statements.
    #[must_use]
    pub const fn as_pragma_str(&self) -> &'static str {
        match self {
            Self::Full => "FULL",
            Self::Normal => "NORMAL",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StorageConfig {
    pub database_path: String,
    /// Independent SQLite readers. Zero selects an automatic bounded count.
    #[serde(default)]
    pub reader_count: usize,
    /// SQLite synchronous pragma mode (FULL by default for safety, or NORMAL for throughput).
    /// Note: FULL depends on underlying storage honoring fsync/flush; it does not grant
    /// absolute immunity to power loss.
    #[serde(default, alias = "sqlite_synchronous")]
    pub synchronous: SqliteSynchronous,
    pub encryption_key_source: EncryptionKeySource,
    /// Path to the base64-encoded 32-byte master key file, used when
    /// `encryption_key_source = "file"` (OP-29). Required in that mode;
    /// the file must have mode 0600.
    #[serde(default)]
    pub encryption_key_file: Option<String>,
    #[serde(default)]
    pub maintenance: MaintenanceConfig,
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self {
            database_path: "~/.openproxy/data.db".into(),
            reader_count: 0,
            synchronous: SqliteSynchronous::Full,
            encryption_key_source: EncryptionKeySource::Env,
            encryption_key_file: None,
            maintenance: MaintenanceConfig::default(),
        }
    }
}

impl_string_enum! {
    #[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
    #[serde(rename_all = "lowercase")]
    pub enum EncryptionKeySource {
        #[default]
        Env => "env",
        File => "file",
    }
    error: "encryption_key_source"
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MaintenanceConfig {
    #[serde(default = "default_auto_vacuum")]
    pub auto_vacuum: bool,
    #[serde(default = "default_maintenance_interval_secs")]
    pub interval_secs: u64,
    #[serde(default = "default_usage_retention_days")]
    pub usage_retention_days: u32,
    #[serde(default = "default_usage_daily_rollup_retention_days")]
    pub usage_daily_rollup_retention_days: u32,
    #[serde(default = "default_recording_ttl_secs")]
    pub recording_ttl_secs: i64,
}

fn default_auto_vacuum() -> bool {
    true
}
fn default_maintenance_interval_secs() -> u64 {
    6 * 3600
}
fn default_usage_retention_days() -> u32 {
    7
}
fn default_usage_daily_rollup_retention_days() -> u32 {
    180
}
fn default_recording_ttl_secs() -> i64 {
    300
}

impl Default for MaintenanceConfig {
    fn default() -> Self {
        Self {
            auto_vacuum: default_auto_vacuum(),
            interval_secs: default_maintenance_interval_secs(),
            usage_retention_days: default_usage_retention_days(),
            usage_daily_rollup_retention_days: default_usage_daily_rollup_retention_days(),
            recording_ttl_secs: default_recording_ttl_secs(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RacingConfig {
    pub default_race_size: u8,
    pub max_race_size: u8,
    pub abort_grace_ms: u64,
}

impl Default for RacingConfig {
    fn default() -> Self {
        Self {
            default_race_size: 1,
            max_race_size: 8,
            abort_grace_ms: 500,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct TimeoutsConfig {
    pub connect_ms: u64,
    pub request_send_ms: u64,
    pub ttft_ms: u64,
    pub idle_chunk_ms: u64,
    pub total_ms: u64,
}

impl Default for TimeoutsConfig {
    fn default() -> Self {
        Self {
            connect_ms: 5_000,
            request_send_ms: 10_000,
            ttft_ms: 6_000,
            idle_chunk_ms: 120_000,
            total_ms: 300_000,
        }
    }
}

pub const IDLE_CHUNK_RETRYABLE_DEFAULT: bool = false;

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct RetriesConfig {
    pub max_attempts: u8,
    pub backoff_base_ms: u64,
    pub backoff_factor: u8,
    pub backoff_jitter_pct: u8,
    #[serde(default = "default_idle_chunk_retryable")]
    pub idle_chunk_retryable: bool,
    #[serde(default = "default_combo_max_attempts")]
    pub combo_max_attempts: u8,
}

fn default_idle_chunk_retryable() -> bool {
    IDLE_CHUNK_RETRYABLE_DEFAULT
}

fn default_combo_max_attempts() -> u8 {
    1
}

impl Default for RetriesConfig {
    fn default() -> Self {
        Self {
            max_attempts: 3,
            backoff_base_ms: 200,
            backoff_factor: 2,
            backoff_jitter_pct: 50,
            idle_chunk_retryable: IDLE_CHUNK_RETRYABLE_DEFAULT,
            combo_max_attempts: 1,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct CircuitBreakerConfig {
    pub failure_threshold: u8,
    pub unhealthy_duration_ms: u64,
}

impl Default for CircuitBreakerConfig {
    fn default() -> Self {
        Self {
            failure_threshold: 5,
            unhealthy_duration_ms: 60_000,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct CooldownConfig {
    pub cooldown_secs: u64,
    #[serde(default = "default_cooldown_max_secs")]
    pub max_secs: u64,
    #[serde(default = "default_cooldown_factor")]
    pub factor: u32,
}

fn default_cooldown_max_secs() -> u64 {
    3600
}
fn default_cooldown_factor() -> u32 {
    2
}

impl Default for CooldownConfig {
    fn default() -> Self {
        Self {
            cooldown_secs: 60,
            max_secs: default_cooldown_max_secs(),
            factor: default_cooldown_factor(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuotaProtectionConfig {
    #[serde(default = "default_quota_protection_enabled")]
    pub enabled: bool,
    #[serde(default = "default_quota_protection_threshold")]
    pub threshold_percentage: u32,
}

fn default_quota_protection_enabled() -> bool {
    true
}
fn default_quota_protection_threshold() -> u32 {
    10
}

impl Default for QuotaProtectionConfig {
    fn default() -> Self {
        Self {
            enabled: default_quota_protection_enabled(),
            threshold_percentage: default_quota_protection_threshold(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModalityRoutingConfig {
    /// Drop combo targets that cannot accept the request's input modalities.
    ///
    /// Today only images are gated: when the payload carries `image_url` /
    /// `input_image` parts, targets whose model does not advertise `image`
    /// in `input_modalities` are removed before routing. Combos are
    /// advertised with the union of their leaves' capabilities, so without
    /// this gate a text-only first hop happily accepts a vision request and
    /// fails upstream with a non-retryable 400.
    #[serde(default = "default_modality_routing_enabled")]
    pub enabled: bool,
    /// Keep the unfiltered target set when no target accepts the request.
    ///
    /// A combo with no vision-capable leaf would otherwise return
    /// `no_healthy_targets`. With this on (the default) the gate logs the
    /// mismatch and falls back to the previous behaviour, letting the
    /// upstream reject the request instead of the proxy.
    #[serde(default = "default_modality_routing_fallback")]
    pub fallback_to_text_only: bool,
}

fn default_modality_routing_enabled() -> bool {
    true
}

fn default_modality_routing_fallback() -> bool {
    true
}

impl Default for ModalityRoutingConfig {
    fn default() -> Self {
        Self {
            enabled: default_modality_routing_enabled(),
            fallback_to_text_only: default_modality_routing_fallback(),
        }
    }
}

/// Masking of target failures before they leave the proxy.
///
/// A request routed through a combo must not learn which provider or model
/// served it, which account ran out of quota, or what the upstream body said:
/// that is operator-side information and, on a sold combo, the product itself.
/// With this on, any `4xx`/`5xx` a combo would answer leaves as a generic class
/// keyed on the status ([`crate::CoreError::masked_upstream`]): the caller's own
/// payload was refused (400/413/422), nothing matched (404), the upstream is
/// under pressure (429 with `Retry-After`), the model did not answer (504) or it
/// is unavailable (502).
///
/// The one family never masked is the caller's own quota/plan rejection
/// (`QuotaExceeded`, `InsufficientCredits`): this proxy produces it, never a
/// target, and it is the only actionable information a paying customer has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetErrorMaskingConfig {
    /// Replace target failures with a generic message when the request was
    /// routed through a real combo.
    #[serde(default = "default_target_error_masking_enabled")]
    pub enabled: bool,
}

fn default_target_error_masking_enabled() -> bool {
    true
}

impl Default for TargetErrorMaskingConfig {
    fn default() -> Self {
        Self {
            enabled: default_target_error_masking_enabled(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SmartWarmupConfig {
    #[serde(default = "default_smart_warmup_enabled")]
    pub enabled: bool,
    #[serde(default = "default_smart_warmup_interval")]
    pub interval_secs: u64,
    #[serde(default = "default_smart_warmup_models")]
    pub models: Box<[String]>,
}

fn default_smart_warmup_enabled() -> bool {
    true
}
fn default_smart_warmup_interval() -> u64 {
    3600
}

fn default_smart_warmup_models() -> Box<[String]> {
    vec!["gemini-pro".to_string(), "claude".to_string()].into_boxed_slice()
}

impl Default for SmartWarmupConfig {
    fn default() -> Self {
        Self {
            enabled: default_smart_warmup_enabled(),
            interval_secs: default_smart_warmup_interval(),
            models: default_smart_warmup_models(),
        }
    }
}

impl_string_enum! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default, Hash)]
    #[serde(rename_all = "snake_case")]
    pub enum CooldownMode {
        #[default]
        Flat => "flat",
        Exponential => "exponential",
        None => "none" | "disabled" | "off",
    }
    error: "cooldown_mode"
}

impl_string_enum! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Hash)]
    #[serde(rename_all = "snake_case")]
    pub enum PiiEntity {
        Email => "email",
        Phone => "phone",
        #[serde(alias = "ipv4", alias = "ipv6")]
        Ip => "ip" | "ipv4" | "ipv6",
        #[serde(alias = "card")]
        CreditCard => "credit_card" | "card",
        #[serde(alias = "key", alias = "api_key")]
        Secret => "secret" | "key" | "api_key",
        #[serde(alias = "name")]
        Person => "person" | "name",
    }
    core_error: "pii_entity"
}

impl PiiEntity {
    pub const ALL: [Self; 6] = [
        Self::Email,
        Self::Phone,
        Self::Ip,
        Self::CreditCard,
        Self::Secret,
        Self::Person,
    ];

    #[must_use]
    pub const fn placeholder_prefix(self) -> &'static str {
        match self {
            Self::Email => "EMAIL",
            Self::Phone => "PHONE",
            Self::Ip => "IP",
            Self::CreditCard => "CARD",
            Self::Secret => "KEY",
            Self::Person => "PERSON",
        }
    }
}

fn deserialize_dedup_entities<'de, D>(deserializer: D) -> Result<Vec<PiiEntity>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let list = Vec::<PiiEntity>::deserialize(deserializer)?;
    let mut seen = std::collections::HashSet::with_capacity(list.len());
    let mut out = Vec::with_capacity(list.len());
    for item in list {
        if seen.insert(item) {
            out.push(item);
        }
    }
    Ok(out)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PiiConfig {
    #[serde(default = "default_pii_enabled", alias = "enabled")]
    pub pii_enabled: bool,
    #[serde(default = "default_pii_reversible", alias = "reversible")]
    pub pii_reversible: bool,
    #[serde(default = "default_pii_redact_logs", alias = "redact_logs")]
    pub pii_redact_logs: bool,
    #[serde(
        default = "default_pii_entities",
        alias = "entities",
        deserialize_with = "deserialize_dedup_entities"
    )]
    pub pii_entities: Vec<PiiEntity>,
}

fn default_pii_enabled() -> bool {
    false
}

fn default_pii_reversible() -> bool {
    true
}

fn default_pii_redact_logs() -> bool {
    true
}

fn default_pii_entities() -> Vec<PiiEntity> {
    PiiEntity::ALL.to_vec()
}

impl Default for PiiConfig {
    fn default() -> Self {
        Self {
            pii_enabled: default_pii_enabled(),
            pii_reversible: default_pii_reversible(),
            pii_redact_logs: default_pii_redact_logs(),
            pii_entities: default_pii_entities(),
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/config__tests.rs"]
mod tests;
