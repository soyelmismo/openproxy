#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

#[macro_use]
pub mod macros;
pub mod redaction;
pub use macros::FromDb;
pub mod time;
pub use time::now_ms;

pub mod config;
pub mod error;
pub mod error_classification;
pub use error_classification::UpstreamErrorClass;
pub mod ids;
pub mod message;
pub mod providers;
pub mod proxy_endpoint;

pub mod quota;
pub mod responses;

pub mod client_profile;
pub use client_profile::ClientProfile;

pub mod accounts;
pub mod capabilities;
pub mod models;

pub use accounts::{Account, HealthStatus};
pub use models::{Model, ModelsRefreshedEvent, UpsertResult, publish_models_refreshed};

/// Converts a byte slice into a lowercase hexadecimal string without external dependencies.
#[inline]
pub fn to_hex_lower(bytes: &[u8]) -> String {
    const HEX_CHARS: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX_CHARS[(b >> 4) as usize] as char);
        s.push(HEX_CHARS[(b & 0x0f) as usize] as char);
    }
    s
}
pub mod notifications;
pub use notifications::{NotificationEvent, publish_notification};
pub mod usage;
pub use usage::{
    BillingSource,
    RecentUsageRow, StageEvent, USAGE_FLAG_CLIENT_RESPONSE, USAGE_FLAG_COMPLETION_ESTIMATED,
    USAGE_FLAG_IS_STREAMING, USAGE_FLAG_PROMPT_ESTIMATED, USAGE_FLAG_PROXY_ROTATED,
    USAGE_FLAG_RACE_LOST, USAGE_FLAG_STREAM_COMPLETE, UsageInput, publish_stage_event,
    publish_usage_row,
};
pub mod endpoint;
pub use endpoint::EndpointKind;
pub mod images;
pub use images::{
    HordeAsyncSubmitResponse, HordeCheckResponse, HordeGenerationItem, HordeStatusResponse,
    ImageData, ImageEditRequest, ImageGenerationRequest, ImageGenerationResponse, ImageUsage,
    ImageUsageInputTokensDetails,
};
pub mod embeddings;
pub use embeddings::{
    EmbeddingBatchItem, EmbeddingInput, EmbeddingItem, EmbeddingModalities, EmbeddingModality,
    EmbeddingObject, EmbeddingPart, EmbeddingRequest, EmbeddingResponse, EmbeddingUsage,
    EmbeddingVector,
};

pub use error::{CancelReason, CoreError, ErrorContext, OptionExt, Result, ResultExt};
pub use ids::{
    AccountId, ApiKeyId, ComboId, ComboTargetId, ModelId, ModelRowId, ProviderId, RequestId,
    TraceId, UsageId, format_as_v4_uuid, u64_to_v4_uuid,
};
pub use message::{
    OpenAIChoice, OpenAIMessage, OpenAIRequest, OpenAIRequestView, OpenAIResponse, OpenAIUsage,
    PromptTokensDetails, TargetFormat, TargetFormatDescriptor, UsagePresence,
    extract_content_part_text, extract_content_text, map_stop_reason_to_finish_reason,
};
/// One USD expressed in micro-USDC ledger units (`1_000_000` units = `$1.00`).
pub const UNITS_PER_USD: i64 = 1_000_000;
/// Floating-point form of [`UNITS_PER_USD`] for USD/unit conversions.
pub const UNITS_PER_USD_F64: f64 = 1_000_000.0;

pub use providers::{
    AuthType, DEFAULT_PROXY_ROTATION_ERRORS, DiscoveredModel, FormatsMetadata, NewProvider,
    Provider, ProviderFormat, ProviderFormatDescriptor, ProviderMetadata, RateLimitScope,
};
pub mod combos;
pub mod pricing_schedule;
pub use capabilities::{
    ModelCapabilities, find_substring_match, infer_capabilities, infer_context_length,
    infer_default_output_modalities, infer_family, infer_input_modalities,
    infer_input_modalities_for_model, infer_input_modalities_json, infer_max_output_tokens,
    infer_model_type, infer_output_modalities, infer_output_modalities_json,
    resolve_effective_model_type,
};
pub use combos::{
    apply_pricing_discount, validate_pricing_discount_pct,
    AddTargetInput, Combo, ComboTarget, ComboTargetSystemPrefix, ComboTargetWithModel,
    ComboTimeoutOverrides, CreateSystemPrefixInput, MAX_SUB_COMBO_DEPTH, MAX_TIMEOUT_OVERRIDE_MS,
    MIN_TIMEOUT_OVERRIDE_MS, PriorityMode, Strategy, TargetExecutionId, UpdateSystemPrefixInput,
};
pub use config::{
    CircuitBreakerConfig, CompressionMode, CooldownConfig, CooldownMode, EncryptionKeySource,
    IDLE_CHUNK_RETRYABLE_DEFAULT, MaintenanceConfig, ModalityRoutingConfig, PiiConfig, PiiEntity,
    QuotaProtectionConfig, RacingConfig, RetriesConfig, ServerConfig, SmartWarmupConfig,
    SqliteSynchronous, StorageConfig, TargetErrorMaskingConfig, TimeoutsConfig,
};
pub use pricing_schedule::{
    MAX_OFF_PEAK_DATES, MAX_PEAK_WINDOWS, OffPeakDate, PeakClock, PeakWindow, PricingRate,
    PricingSchedule, SCHEDULE_TIMEZONE,
};
pub use quota::{
    AccountQuota, ModelQuotaDetail, QuotaPool, QuotaPoolStatus, QuotaSource, now_unix_secs_str,
    zai_remaining_fraction,
};
pub use responses::{ReasoningItem, ResponsesContent, ResponsesInputItem, ResponsesRequest};
pub mod model_normalize;
pub use model_normalize::{
    candidate_normalized_forms, model_id_matches_target, normalize_model_id,
};

pub mod selection_registry;
pub use selection_registry::SelectionRegistry;
pub mod context;
pub use context::{CustomProviderMeta, ResolvedTarget};

pub mod timestamp;
pub mod update;
pub use update::UpdateField;

pub mod oauth;
pub use oauth::{DeviceAuthorizationResponse, TokenResponse};

pub mod systemone;
pub use systemone::{
    SystemOneAnswer, SystemOneQuestion, SystemOneQuestionType, SystemOneRequest, SystemOneResponse,
    SystemOneUsage,
};

pub mod backup;
pub use backup::*;

pub mod histogram;
pub use histogram::{Log2Histogram, NUM_LOG2_BUCKETS};

pub mod zdr;
