//! Memory, reference-cycle, and struct-layout regression contracts for
//! `openproxy-pipeline`.

use openproxy_adapters::upstream::UpstreamClient;
use openproxy_db::DbPool;
use openproxy_db::secrets::MasterKey;
use openproxy_pipeline::circuit_breaker::CircuitBreakerRegistry;
use openproxy_pipeline::message_threads::{MessageThreadKey, MessageThreadRegistry};
use openproxy_pipeline::predictive_rate_limit::PredictiveRateLimiter;
use openproxy_pipeline::race_sink::DirectSink;
use openproxy_pipeline::session_affinity::SessionAffinityRegistry;
use openproxy_pipeline::timeouts::Timeouts;
use openproxy_pipeline::translation::AnthropicSseEvent;
use openproxy_pipeline::{Pipeline, PipelineConfig, PipelineRequest, PipelineServices};
use openproxy_types::SelectionRegistry;
use openproxy_types::config::{
    CircuitBreakerConfig, ModalityRoutingConfig, PiiConfig, QuotaProtectionConfig, RacingConfig,
    RetriesConfig, TargetErrorMaskingConfig, TimeoutsConfig,
};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

fn minimal_config() -> PipelineConfig {
    let (bg_tx, _bg_rx) = tokio::sync::mpsc::channel(1);
    PipelineConfig {
        defaults: Timeouts::from_config(&TimeoutsConfig::default()),
        racing: RacingConfig::default(),
        retries: RetriesConfig::default(),
        max_attempts: 1,
        master_key: Arc::new(MasterKey::generate().expect("generate master key")),
        adapters: Arc::new(Vec::new()),
        cooldown_secs: 60,
        cooldown_max_secs: 3600,
        cooldown_factor: 2,
        upstream_client: UpstreamClient::new(),
        oauth_provider_registry: None,
        compression_mode: openproxy_compression::CompressionMode::Off,
        idle_chunk_retryable: true,
        quota_protection: QuotaProtectionConfig::default(),
        pii_config: PiiConfig::default(),
        modality_routing: ModalityRoutingConfig::default(),
        error_masking: TargetErrorMaskingConfig::default(),
        background_tx: bg_tx,
    }
}

fn minimal_services() -> PipelineServices {
    PipelineServices {
        record_bodies_and_headers: Arc::new(AtomicBool::new(false)),
        selection_registry: Arc::new(SelectionRegistry::new()),
        circuit_breaker: CircuitBreakerRegistry::new(&CircuitBreakerConfig {
            failure_threshold: 5,
            unhealthy_duration_ms: 60_000,
        }),
        predictive_limiter: Arc::new(PredictiveRateLimiter::new()),
        session_affinity: Arc::new(SessionAffinityRegistry::new()),
        message_threads: Arc::new(MessageThreadRegistry::new()),
    }
}

/// Regression contract: registering a `Pipeline` in `PROCESS_PIPELINE_STATE`
/// must NOT create a strong reference cycle
/// `PROCESS_PIPELINE_STATE -> LatencyBudget -> DbPool -> Arc<Mutex<Connection>>`.
#[test]
fn process_pipeline_state_has_no_db_pool_reference_cycle() {
    let pool = DbPool::test_pool_with_prefix("openproxy-mem-cycle-test")
        .expect("create temporary test DbPool");
    let weak_writer = Arc::downgrade(&pool.writer_arc());

    let pipeline = Pipeline::with_db_pool_services(pool, minimal_config(), minimal_services());
    assert!(
        weak_writer.upgrade().is_some(),
        "writer Arc must stay alive while Pipeline owns DbPool"
    );

    drop(pipeline);

    assert!(
        weak_writer.upgrade().is_none(),
        "PROCESS_PIPELINE_STATE must not retain a strong reference cycle to DbPool/Connection"
    );
}

/// Layout guards protecting memory-footprint optimizations on hot public types.
#[test]
fn pipeline_layout_size_guards() {
    let direct_sink_size = std::mem::size_of::<DirectSink>();
    assert!(
        direct_sink_size <= 24,
        "DirectSink grew beyond 24 bytes (got {direct_sink_size}): keep single-Arc layout"
    );

    let pipeline_req_size = std::mem::size_of::<PipelineRequest>();
    assert!(
        pipeline_req_size <= 1024,
        "PipelineRequest grew beyond 1024 bytes (got {pipeline_req_size})"
    );

    let thread_key_size = std::mem::size_of::<MessageThreadKey>();
    assert!(
        thread_key_size <= 32,
        "MessageThreadKey grew beyond 32 bytes (got {thread_key_size}): keep Copy hash key"
    );

    let anthropic_event_size = std::mem::size_of::<AnthropicSseEvent>();
    assert!(
        anthropic_event_size <= 128,
        "AnthropicSseEvent grew beyond 128 bytes (got {anthropic_event_size}): keep MessageStart boxed"
    );
}
