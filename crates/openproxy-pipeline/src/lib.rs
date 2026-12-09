#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

pub mod pipeline;
pub use pipeline::{
    ErrorPhase, FailureContext, PartialFailureParams, Pipeline, PipelineConfig, PipelineRequest,
    PipelineResult, PipelineServices, SSE_DONE_BYTES, SingleExecutionParams,
    is_upstream_health_issue, parse_retry_after_ms,
};
pub mod race_sink;
pub use race_sink::{StreamSink, StreamSinkError};
pub use streaming::{StreamAction, StreamingChunkStage, StreamingStagePipeline};
pub use streaming_state::ReasoningNormalizer;

pub mod circuit_breaker;
pub mod claude_tool_names;
pub mod context;
pub mod credentials;
pub mod credit_budget;
pub mod credits_gate;
pub mod error_classification;
pub mod execution;
pub mod formatting;
pub mod inline_tools;
pub mod load_balancing;
pub mod oauth;
pub mod predictive_rate_limit;
pub use predictive_rate_limit::{PredictiveRateLimiter, TargetRateState, TargetReadiness};
pub mod latency_budget;
pub use latency_budget::LatencyBudget;
pub mod proxy_race;
pub mod quotas;
pub mod racing;
pub use proxy_race::run_proxy_race;
pub mod repository;
pub mod response_ext;
pub mod retry;
pub use repository::SqlitePipelineRepository;
pub use repository::{AsyncPipelineRepository, BlockingPipelineRepository};
mod dispatcher;
pub mod pii;
pub mod policy;
pub use pii::{PiiEngine, PiiRestorationStage, PiiSession, StreamingWindowReplacer};
pub use policy::EffectiveTargetPolicy;
pub mod message_threads;
pub mod redact;
pub mod response_sanitizer;
pub mod schema_sanitizer;
pub use message_threads::{MessageThreadKey, MessageThreadRegistry};
pub mod session_affinity;
pub mod sse;
pub mod sse_accumulator;
pub use session_affinity::{SessionAffinityKey, SessionAffinityRegistry};
pub mod stage;
pub mod stages;
pub mod streaming;
pub mod streaming_state;
#[cfg(test)]
#[path = "../tests/unit/test_utils.rs"]
pub mod test_utils;
pub mod think_extractor;
pub mod timeouts;
pub mod translation;
pub mod usage_tracker;
pub mod worker;
pub(crate) mod zdr_guard;

#[cfg(test)]
#[path = "../tests/unit/error_masking_tests.rs"]
mod error_masking_tests;

pub use response_ext::ResponseExt;

#[cfg(feature = "benchmark-profile")]
pub use worker::profile;

#[cfg(test)]
#[path = "../tests/unit/real_capture_tests.rs"]
mod real_capture_tests;
#[cfg(test)]
#[path = "../tests/unit/recorded_body_tests.rs"]
mod recorded_body_tests;
#[cfg(test)]
#[path = "../tests/unit/repository_tests.rs"]
mod repository_tests;
