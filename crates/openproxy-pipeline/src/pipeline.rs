use crate::circuit_breaker::CircuitBreakerRegistry;
use crate::timeouts::Timeouts;
use crate::translation::OpenAIResponse;
use chrono;
use openproxy_adapters::upstream::UpstreamClient;
use openproxy_compression::stats::CompressionStats;
use openproxy_db::secrets::MasterKey;
use openproxy_types::SelectionRegistry;
use openproxy_types::combos::{Combo, ComboTarget};
use openproxy_types::config::{RacingConfig, RetriesConfig};
use openproxy_types::error::CoreError;
use openproxy_types::ids::{ApiKeyId, ComboId, ProviderId, RequestId, TraceId};
use rusqlite::Connection;

use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, LazyLock, Weak};

/// Canonical Chat Completions terminator. AGENTS.md 4.5: every completed
/// stream must end with this frame, so each emission site flushes the
/// normalizer and PII stage buffers before sending it.
pub const SSE_DONE_BYTES: bytes::Bytes = bytes::Bytes::from_static(b"data: [DONE]\n\n");

#[derive(Clone)]
pub struct PipelineConfig {
    pub defaults: Timeouts,
    pub racing: RacingConfig,
    pub retries: RetriesConfig,
    pub max_attempts: u8,
    pub master_key: Arc<MasterKey>,
    pub adapters: Arc<Vec<openproxy_adapters::adapters::ProviderAdapterEnum>>,
    pub cooldown_secs: u64,
    pub cooldown_max_secs: u64,
    pub cooldown_factor: u32,
    pub upstream_client: Arc<UpstreamClient>,
    pub oauth_provider_registry: Option<Arc<dyn crate::oauth::PipelineOAuthRegistry>>,
    pub compression_mode: openproxy_compression::CompressionMode,
    pub idle_chunk_retryable: bool,
    pub quota_protection: openproxy_types::config::QuotaProtectionConfig,
    pub pii_config: openproxy_types::config::PiiConfig,
    pub modality_routing: openproxy_types::config::ModalityRoutingConfig,
    /// Replace a target failure with a generic message when the request was
    /// routed through a real combo (see [`CoreError::masked_for_client`]).
    pub error_masking: openproxy_types::config::TargetErrorMaskingConfig,
    pub background_tx: tokio::sync::mpsc::Sender<crate::worker::BackgroundJob>,
}

/// Request-local map `ProviderId -> pinned adapter`, shared through `Arc` so
/// that clones of a `PipelineRequest` (retries, races) observe the same pins.
/// Never global, never thread-local.
pub type PinnedAdapters = Arc<
    parking_lot::Mutex<
        std::collections::HashMap<
            ProviderId,
            Arc<openproxy_adapters::adapters::ProviderAdapterEnum>,
        >,
    >,
>;

#[derive(Debug, Clone)]
pub struct PipelineRequest {
    pub request_id: RequestId,
    pub trace_id: TraceId,
    pub combo_id: ComboId,
    pub openai_request: Arc<openproxy_types::OpenAIRequest>,
    pub client_disconnected: tokio::sync::watch::Receiver<Option<openproxy_types::CancelReason>>,
    pub stream_sink: Option<crate::race_sink::StreamSink>,
    pub api_key_id: Option<ApiKeyId>,
    pub race_cancel: Option<openproxy_adapters::upstream::CancellationToken>,
    pub combo_override: Option<Combo>,
    pub targets_override: Option<Vec<openproxy_types::combos::ComboTarget>>,
    pub request_headers: Arc<std::collections::BTreeMap<String, String>>,
    pub request_body_json: Option<bytes::Bytes>,
    pub race_cancelled: bool,
    pub endpoint_kind: openproxy_types::endpoint::EndpointKind,
    pub compressed_messages: Arc<std::sync::OnceLock<Option<Vec<openproxy_types::OpenAIMessage>>>>,
    pub pii_session: Arc<parking_lot::Mutex<Option<crate::pii::PiiSession>>>,
    pub compression_stats: Arc<parking_lot::Mutex<Option<CompressionStats>>>,
    pub proxy_override: Option<(String, String)>,
    /// Resolved independently for each target attempt, never shared by a race.
    pub active_system_prefix: Option<String>,

    /// Adapter pins captured for this request, keyed by provider id.
    ///
    /// The first stage that resolves a provider captures the adapter here;
    /// every later consumer (body wrap, headers, chat URL, finalization) and
    /// every clone of this request (retries, races) reuses that exact
    /// instance instead of re-resolving from `PipelineConfig::adapters`, which
    /// may have been refreshed meanwhile. Shared through `Arc`, so cloning the
    /// request never forks the decision.
    pub pinned_adapters: PinnedAdapters,
    /// When true (Zero Data Retention), payloads and headers are never
    /// persisted, in-memory session/thread caches are bypassed, errors are
    /// sanitized to metadata only, and sensitive buffers are zeroized on drop.
    pub zdr: bool,
}

static EMPTY_OPENAI_REQUEST: LazyLock<Arc<openproxy_types::OpenAIRequest>> = LazyLock::new(|| {
    Arc::new(openproxy_types::OpenAIRequest {
        model: String::new(),
        messages: Vec::new(),
        stream: false,
        temperature: None,
        max_tokens: None,
        top_p: None,
        stop: None,
        tools: None,
        tool_choice: None,
        top_k: None,
        user: None,
        extra: serde_json::Map::new(),
    })
});

static EMPTY_COMPRESSED_MESSAGES: LazyLock<
    Arc<std::sync::OnceLock<Option<Vec<openproxy_types::OpenAIMessage>>>>,
> = LazyLock::new(|| Arc::new(std::sync::OnceLock::new()));

static EMPTY_REQUEST_HEADERS: LazyLock<Arc<std::collections::BTreeMap<String, String>>> =
    LazyLock::new(|| Arc::new(std::collections::BTreeMap::new()));

impl Drop for PipelineRequest {
    fn drop(&mut self) {
        if !self.zdr {
            return;
        }
        if let Some(ref mut b) = self.request_body_json {
            let _ = openproxy_types::zdr::zeroize_bytes_if_unique(b);
        }
        let owned_req =
            std::mem::replace(&mut self.openai_request, Arc::clone(&EMPTY_OPENAI_REQUEST));
        if let Some(mut req) = Arc::into_inner(owned_req) {
            openproxy_types::zdr::zeroize_openai_request(&mut req);
        }
        let owned_comp = std::mem::replace(
            &mut self.compressed_messages,
            Arc::clone(&EMPTY_COMPRESSED_MESSAGES),
        );
        if let Some(mut lock) = Arc::into_inner(owned_comp)
            && let Some(Some(mut msgs)) = lock.take()
        {
            for msg in &mut msgs {
                openproxy_types::zdr::zeroize_openai_message(msg);
            }
        }
        let owned_hdrs = std::mem::replace(
            &mut self.request_headers,
            Arc::clone(&EMPTY_REQUEST_HEADERS),
        );
        if let Some(mut map) = Arc::into_inner(owned_hdrs) {
            openproxy_types::zdr::zeroize_btreemap_strings(&mut map);
        }
        if let Some((ref mut id, ref mut url)) = self.proxy_override {
            openproxy_types::zdr::zeroize_string(id);
            openproxy_types::zdr::zeroize_string(url);
        }
        self.proxy_override = None;
        if let Some(ref mut prefix) = self.active_system_prefix {
            openproxy_types::zdr::zeroize_string(prefix);
        }
    }
}

impl PipelineRequest {
    pub(crate) fn has_stream_output(&self) -> bool {
        self.stream_sink
            .as_ref()
            .is_some_and(crate::race_sink::StreamSink::has_output)
    }
}

#[derive(Debug)]
pub struct PipelineResult {
    pub status_code: u16,
    pub error: Option<CoreError>,
    pub final_response: Option<OpenAIResponse>,
    pub attempts: u8,
    pub usage_tuple: Option<(RequestId, u8, openproxy_types::ids::ComboTargetId)>,
}

pub struct FailureContext<'a> {
    pub attempt: u8,
    pub race_size: u8,
    pub err: &'a CoreError,
    pub started: std::time::Instant,
    pub model: Option<&'a openproxy_types::models::Model>,
    pub connect_ms: Option<u64>,
    pub ttft_ms: Option<u64>,
    pub status_code: u16,
    pub proxy_url: Option<String>,
    pub proxy_status: Option<String>,
}

pub struct SingleExecutionParams<'a> {
    pub req: PipelineRequest,
    pub combo: &'a Combo,
    pub resolved_target: &'a crate::context::ResolvedTarget,
    pub attempt: u8,
    pub race_size: u8,
    pub total_targets: u8,
    pub race_cancel: &'a openproxy_adapters::upstream::CancellationToken,
}

pub struct PartialFailureParams<'a> {
    pub req: PipelineRequest,
    pub combo: &'a Combo,
    pub target: &'a ComboTarget,
    pub ctx: FailureContext<'a>,
    pub trace_id: String,
    pub acc: Option<&'a crate::sse_accumulator::ResponseAccumulator>,
    pub chunk_id: Option<&'a str>,
    pub created: u64,
    pub model_name: &'a str,
    pub delivered_response_bytes: usize,
}

#[derive(Clone)]
pub struct Pipeline {
    pub(crate) conn: Arc<parking_lot::Mutex<Connection>>,
    pub(crate) db_pool: Option<openproxy_db::DbPool>,
    pub(crate) config: PipelineConfig,
    pub(crate) circuit_breaker: CircuitBreakerRegistry,
    pub(crate) rr_counters: Arc<dashmap::DashMap<ComboId, std::sync::atomic::AtomicU64>>,
    pub(crate) selection_registry: Arc<SelectionRegistry>,
    pub(crate) record_bodies_and_headers: Arc<AtomicBool>,
    pub predictive_limiter: Arc<crate::predictive_rate_limit::PredictiveRateLimiter>,
    pub session_affinity: Arc<crate::session_affinity::SessionAffinityRegistry>,
    pub message_threads: Arc<crate::message_threads::MessageThreadRegistry>,
    /// Adaptive TTFT budgets learned from the usage table (see
    /// `latency_budget`): shortens the wait on targets known to be fast when
    /// they hang, without ever extending the resolved timeout.
    pub latency_budget: Arc<crate::latency_budget::LatencyBudget>,
    /// Per-key admission lanes for prepaid credit keys: one request per key is
    /// in flight from admission until its debit is persisted (see
    /// [`crate::credits_gate`]). Keys without ledger rows never allocate a lane.
    pub(crate) credits_gate: Arc<crate::credits_gate::CreditsAdmissionGate>,
    pub tracker: crate::usage_tracker::UsageTracker,
    pub dispatcher: crate::dispatcher::UpstreamDispatcher,
    pub(crate) repo: Arc<dyn crate::repository::PipelineRepository>,
}

pub struct PipelineServices {
    pub record_bodies_and_headers: Arc<AtomicBool>,
    pub selection_registry: Arc<SelectionRegistry>,
    pub circuit_breaker: CircuitBreakerRegistry,
    pub predictive_limiter: Arc<crate::predictive_rate_limit::PredictiveRateLimiter>,
    pub session_affinity: Arc<crate::session_affinity::SessionAffinityRegistry>,
    pub message_threads: Arc<crate::message_threads::MessageThreadRegistry>,
}

type SharedRrCounters = Arc<dashmap::DashMap<ComboId, AtomicU64>>;
type SharedLatencyBudgetCache = Arc<crate::latency_budget::LatencyBudgetCache>;
type SharedPipelineProcessState = (
    Weak<parking_lot::Mutex<Connection>>,
    SharedRrCounters,
    SharedLatencyBudgetCache,
);

/// Process-wide cache of `rr_counters` and `LatencyBudgetCache` keyed by the
/// shared DB writer `Arc` address. Holds no strong reference to `DbPool` or
/// `Connection`, so dropped test databases release their `Weak` immediately.
static PROCESS_PIPELINE_STATE: LazyLock<dashmap::DashMap<usize, SharedPipelineProcessState>> =
    LazyLock::new(|| dashmap::DashMap::with_shard_amount(4));

fn shared_rr_and_latency_budget(
    conn: &Arc<parking_lot::Mutex<Connection>>,
    db_pool: Option<&openproxy_db::DbPool>,
) -> (SharedRrCounters, Arc<crate::latency_budget::LatencyBudget>) {
    let key = Arc::as_ptr(conn) as usize;
    let (rr, budget_cache) = match PROCESS_PIPELINE_STATE.entry(key) {
        dashmap::mapref::entry::Entry::Occupied(mut entry) => {
            let (weak, rr, cache) = entry.get();
            if weak.upgrade().is_some_and(|live| Arc::ptr_eq(&live, conn)) {
                (Arc::clone(rr), Arc::clone(cache))
            } else {
                let new_rr = Arc::new(dashmap::DashMap::with_shard_amount(16));
                let new_cache = Arc::new(crate::latency_budget::LatencyBudgetCache::new());
                entry.insert((
                    Arc::downgrade(conn),
                    Arc::clone(&new_rr),
                    Arc::clone(&new_cache),
                ));
                (new_rr, new_cache)
            }
        }
        dashmap::mapref::entry::Entry::Vacant(entry) => {
            let new_rr = Arc::new(dashmap::DashMap::with_shard_amount(16));
            let new_cache = Arc::new(crate::latency_budget::LatencyBudgetCache::new());
            entry.insert((
                Arc::downgrade(conn),
                Arc::clone(&new_rr),
                Arc::clone(&new_cache),
            ));
            (new_rr, new_cache)
        }
    };
    if PROCESS_PIPELINE_STATE.len() >= 16 {
        PROCESS_PIPELINE_STATE.retain(|_, (weak, _, _)| weak.strong_count() > 0);
    }
    let budget = crate::latency_budget::LatencyBudget::with_shared_cache(budget_cache, db_pool);
    (rr, budget)
}

impl Pipeline {
    /// Per-provider rate-limit machinery switch (migration 000137, column
    /// `providers.predictive_rate_limit_enabled`, default ON). When a provider
    /// turns it off, none of its targets are predictively skipped, retried
    /// against the learned windows, or parked via `accounts.rate_limited_until`.
    /// Unknown providers default to enabled.
    pub fn provider_rate_limit_enabled(&self, provider_id: &ProviderId) -> bool {
        self.config
            .adapters
            .iter()
            .find(|a| a.id() == provider_id)
            .is_none_or(|a| a.config().predictive_rate_limit_enabled)
    }

    pub fn repo(&self) -> Arc<dyn crate::repository::PipelineRepository> {
        Arc::clone(&self.repo)
    }

    pub fn async_repo(&self) -> Arc<dyn crate::repository::AsyncPipelineRepository> {
        Arc::new(crate::repository::BlockingPipelineRepository::new(
            self.repo(),
        ))
    }

    pub(crate) async fn read_db<R, F>(&self, operation: F) -> openproxy_types::Result<R>
    where
        R: Send + 'static,
        F: FnOnce(&Connection) -> openproxy_types::Result<R> + Send + 'static,
    {
        if let Some(pool) = &self.db_pool {
            return pool.spawn_read(operation).await;
        }
        let conn = Arc::clone(&self.conn);
        tokio::task::spawn_blocking(move || operation(&conn.lock())).await?
    }

    pub fn new(conn: Arc<parking_lot::Mutex<Connection>>, config: PipelineConfig) -> Self {
        Self::with_recording_flag(conn, config, Arc::new(AtomicBool::new(false)))
    }

    pub fn with_recording_flag(
        conn: Arc<parking_lot::Mutex<Connection>>,
        config: PipelineConfig,
        record_bodies_and_headers: Arc<AtomicBool>,
    ) -> Self {
        Self::with_selection_registry(
            conn,
            config,
            record_bodies_and_headers,
            Arc::new(SelectionRegistry::new()),
            CircuitBreakerRegistry::new(&openproxy_types::config::CircuitBreakerConfig {
                failure_threshold: 5,
                unhealthy_duration_ms: 60_000,
            }),
            Arc::new(crate::predictive_rate_limit::PredictiveRateLimiter::new()),
            Arc::new(crate::session_affinity::SessionAffinityRegistry::new()),
        )
    }

    pub fn with_selection_registry(
        conn: Arc<parking_lot::Mutex<Connection>>,
        config: PipelineConfig,
        record_bodies_and_headers: Arc<AtomicBool>,
        selection_registry: Arc<SelectionRegistry>,
        circuit_breaker: CircuitBreakerRegistry,
        predictive_limiter: Arc<crate::predictive_rate_limit::PredictiveRateLimiter>,
        session_affinity: Arc<crate::session_affinity::SessionAffinityRegistry>,
    ) -> Self {
        Self::build(
            conn,
            None,
            config,
            PipelineServices {
                record_bodies_and_headers,
                selection_registry,
                circuit_breaker,
                predictive_limiter,
                session_affinity,
                message_threads: Arc::new(crate::message_threads::MessageThreadRegistry::new()),
            },
        )
    }

    fn build(
        conn: Arc<parking_lot::Mutex<Connection>>,
        db_pool: Option<openproxy_db::DbPool>,
        config: PipelineConfig,
        services: PipelineServices,
    ) -> Self {
        let repo = Arc::new(match &db_pool {
            Some(pool) => crate::repository::SqlitePipelineRepository::with_db_pool(pool.clone()),
            None => crate::repository::SqlitePipelineRepository::new(Arc::clone(&conn)),
        });
        Self::build_with_repo(conn, db_pool, config, services, repo)
    }

    fn build_with_repo(
        conn: Arc<parking_lot::Mutex<Connection>>,
        db_pool: Option<openproxy_db::DbPool>,
        config: PipelineConfig,
        services: PipelineServices,
        repo: Arc<dyn crate::repository::PipelineRepository>,
    ) -> Self {
        let PipelineServices {
            record_bodies_and_headers,
            selection_registry,
            circuit_breaker,
            predictive_limiter,
            session_affinity,
            message_threads,
        } = services;
        let tracker = crate::usage_tracker::UsageTracker {
            conn: Arc::clone(&conn),
            background_tx: config.background_tx.clone(),
            record_bodies_and_headers: Arc::clone(&record_bodies_and_headers),
            selection_registry: Arc::clone(&selection_registry),
            cooldown_secs: config.cooldown_secs,
            cooldown_max_secs: config.cooldown_max_secs,
            cooldown_factor: config.cooldown_factor,
            repo: Arc::clone(&repo),
            coordinator: None,
        };
        let mut dispatcher = crate::dispatcher::UpstreamDispatcher::new(
            Arc::clone(&conn),
            config.clone(),
            tracker.clone(),
            Arc::clone(&record_bodies_and_headers),
        );
        dispatcher.message_threads = Some(Arc::clone(&message_threads));
        let (rr_counters, latency_budget) = shared_rr_and_latency_budget(&conn, db_pool.as_ref());
        Self {
            conn,
            db_pool,
            config,
            circuit_breaker,
            rr_counters,
            selection_registry,
            record_bodies_and_headers,
            predictive_limiter,
            session_affinity,
            message_threads,
            latency_budget,
            credits_gate: Arc::new(crate::credits_gate::CreditsAdmissionGate::new()),
            tracker,
            dispatcher,
            repo,
        }
    }

    #[cfg(test)]
    pub(crate) fn with_custom_repo(
        conn: Arc<parking_lot::Mutex<Connection>>,
        config: PipelineConfig,
        repo: Arc<dyn crate::repository::PipelineRepository>,
    ) -> Self {
        Self::build_with_repo(
            conn,
            None,
            config,
            PipelineServices {
                record_bodies_and_headers: Arc::new(AtomicBool::new(false)),
                selection_registry: Arc::new(SelectionRegistry::new()),
                circuit_breaker: CircuitBreakerRegistry::new(
                    &openproxy_types::config::CircuitBreakerConfig {
                        failure_threshold: 5,
                        unhealthy_duration_ms: 60_000,
                    },
                ),
                predictive_limiter: Arc::new(
                    crate::predictive_rate_limit::PredictiveRateLimiter::new(),
                ),
                session_affinity: Arc::new(crate::session_affinity::SessionAffinityRegistry::new()),
                message_threads: Arc::new(crate::message_threads::MessageThreadRegistry::new()),
            },
            repo,
        )
    }

    /// Production constructor: reads use the pool's readers; writes use its writer.
    pub fn with_db_pool_services(
        pool: openproxy_db::DbPool,
        config: PipelineConfig,
        services: PipelineServices,
    ) -> Self {
        Self::build(pool.writer_arc(), Some(pool), config, services)
    }

    pub fn with_journal_coordinator(
        mut self,
        coordinator: Arc<crate::worker::JournalCoordinator>,
    ) -> Self {
        self.tracker.coordinator = Some(coordinator);
        self
    }

    pub fn selection_registry(&self) -> &Arc<SelectionRegistry> {
        &self.selection_registry
    }

    /// The prepaid-credit admission lanes, shared by every clone of this
    /// pipeline. Exposed for tests that assert a key without ledger rows never
    /// takes a lane.
    pub fn credits_gate(&self) -> &Arc<crate::credits_gate::CreditsAdmissionGate> {
        &self.credits_gate
    }

    pub fn is_recording(&self) -> bool {
        self.record_bodies_and_headers
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn prune_circuit_breaker_idle(&self, max_idle: std::time::Duration) -> usize {
        self.circuit_breaker.prune_idle(max_idle)
    }

    pub fn circuit_breaker_len(&self) -> usize {
        self.circuit_breaker.len()
    }

    pub fn set_recording(&self, enabled: bool) {
        self.record_bodies_and_headers
            .store(enabled, std::sync::atomic::Ordering::Relaxed);
    }
}

#[derive(Debug, Clone, Copy)]
pub enum ErrorPhase {
    Resolve,
    Route,
    Retry,
}

impl std::fmt::Display for ErrorPhase {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            ErrorPhase::Resolve => "resolve",
            ErrorPhase::Route => "route",
            ErrorPhase::Retry => "retry",
        };
        write!(f, "{s}")
    }
}

pub fn is_upstream_health_issue(err: &CoreError) -> bool {
    match err {
        CoreError::UpstreamTimeout { phase, .. } => phase != "idle_chunk",
        CoreError::UpstreamConnection(_) => true,
        CoreError::RateLimited { .. } => true,
        CoreError::MaskedUpstream { status, .. } => *status >= 500 || *status == 429,
        CoreError::UpstreamError { status, body, .. } => {
            if *status >= 500 || *status == 429 {
                true
            } else if *status == 400 {
                let lower = body.to_ascii_lowercase();
                lower.contains("model is unavailable")
                    || lower.contains("upstream request failed")
                    || lower.contains("is not supported")
            } else {
                false
            }
        }
        _ => false,
    }
}

pub fn is_model_wide_failure(target: &openproxy_types::ComboTarget, err: &CoreError) -> bool {
    match err {
        CoreError::ModelNotFound { .. } => true,
        CoreError::RateLimited { .. } => {
            target.rate_limit_scope == openproxy_types::RateLimitScope::Model
        }
        CoreError::MaskedUpstream { status, .. } => {
            if *status == 429 || *status == 404 {
                target.rate_limit_scope == openproxy_types::RateLimitScope::Model
            } else {
                false
            }
        }
        CoreError::UpstreamError { status, body, .. } => {
            if *status == 429 {
                target.rate_limit_scope == openproxy_types::RateLimitScope::Model
            } else if *status == 404 {
                true
            } else if *status == 400 {
                let lower = body.to_ascii_lowercase();
                lower.contains("model is unavailable")
                    || lower.contains("is not supported")
                    || lower.contains("does not exist")
                    || lower.contains("model not found")
                    || lower.contains("invalid model")
            } else {
                false
            }
        }
        _ => false,
    }
}

/// Cap parsed Retry-After values at 8 days (in ms) so adversarial headers like
/// `Retry-After: 1e16` cannot overflow `chrono::Duration` or `DateTime`.
const MAX_RETRY_AFTER_MS: u64 = 8 * 24 * 3600 * 1000;

fn parse_retry_after_seconds(trimmed: &str) -> Option<u64> {
    let secs = trimmed.parse::<f64>().ok()?;
    if !secs.is_finite() || secs < 0.0 {
        return None;
    }
    let ms = (secs * 1000.0).min(MAX_RETRY_AFTER_MS as f64) as u64;
    Some(ms)
}

fn parse_retry_after_date(trimmed: &str) -> Option<u64> {
    let parsed = chrono::DateTime::parse_from_rfc2822(trimmed).ok()?;
    let now = chrono::Utc::now();
    let target = parsed.with_timezone(&chrono::Utc);
    let diff_ms = ((target - now).num_milliseconds().max(0) as u64).min(MAX_RETRY_AFTER_MS);
    Some(diff_ms)
}

pub fn parse_retry_after_ms(val: &str) -> Option<u64> {
    let trimmed = val.trim();
    if trimmed.is_empty() {
        return None;
    }
    parse_retry_after_seconds(trimmed).or_else(|| parse_retry_after_date(trimmed))
}

#[cfg(test)]
#[path = "../tests/unit/pipeline.rs"]
mod tests;
