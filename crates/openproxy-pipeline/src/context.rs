use crate::{Pipeline, PipelineRequest};
use openproxy_adapters::adapters::ProviderAdapterEnum;
use openproxy_types::combos::Combo;
use openproxy_types::ids::ProviderId;
use std::sync::Arc;

pub use openproxy_types::context::{CustomProviderMeta, ResolvedTarget};

/// The execution context passed through the pipeline stages.
#[derive(Clone)]
pub struct PipelineContext {
    pub req: PipelineRequest,
    pub pipeline: Pipeline,

    // State populated by outer stages
    pub combo: Option<Combo>,
    pub targets: Vec<ResolvedTarget>,
    pub attempt: u8,
    pub combo_walk_log: Vec<String>,

    // State populated per-target (used by inner PipelineChain)
    pub current_target: Option<ResolvedTarget>,
    pub current_target_attempt: u8,
    pub race_size: u8,
    pub total_targets: u8,
    pub race_cancel: Option<openproxy_adapters::upstream::CancellationToken>,
    pub trace_id: String,
    pub started: Option<std::time::Instant>,

    // State passed between inner stages
    pub resolved_timeouts: Option<crate::timeouts::Timeouts>,
    /// Resolved TTFT ceiling BEFORE the predictive budget shortened it.
    /// The executor retry loop uses it to cap the anti-flapping bump.
    pub ttft_ceiling_ms: Option<u64>,
    pub target_format: Option<openproxy_types::TargetFormat>,
    pub body_bytes: Option<bytes::Bytes>,
    pub(crate) zai_route: Option<crate::stages::zai::ZaiPreparedRoute>,
    pub is_streaming: Option<bool>,
    /// Memoized session fingerprint hash shared across clones of this context
    /// (retries, races, stages) so `extract_session_hash` runs at most once.
    pub(crate) session_hash: Arc<std::sync::OnceLock<Option<u64>>>,
}

impl PipelineContext {
    pub fn new(req: PipelineRequest, pipeline: Pipeline) -> Self {
        let trace_id = req.trace_id.to_string();
        Self {
            req,
            pipeline,
            combo: None,
            targets: Vec::new(),
            attempt: 1,
            combo_walk_log: Vec::new(),
            current_target: None,
            current_target_attempt: 1,
            race_size: 1,
            total_targets: 1,
            race_cancel: None,
            trace_id,
            started: None,
            resolved_timeouts: None,
            ttft_ceiling_ms: None,
            target_format: None,
            body_bytes: None,
            zai_route: None,
            is_streaming: None,
            session_hash: Arc::new(std::sync::OnceLock::new()),
        }
    }

    /// Returns the cached 64-bit session fingerprint hash for this request,
    /// computing it once on first access.
    #[inline]
    pub(crate) fn session_hash(&self) -> Option<u64> {
        *self.session_hash.get_or_init(|| {
            crate::session_affinity::SessionAffinityRegistry::extract_session_hash(&self.req)
        })
    }
}

pub(crate) trait AsOpenAIMessage {
    fn as_message(&self) -> &openproxy_types::OpenAIMessage;
}

impl AsOpenAIMessage for openproxy_types::OpenAIMessage {
    #[inline]
    fn as_message(&self) -> &openproxy_types::OpenAIMessage {
        self
    }
}

impl AsOpenAIMessage for &openproxy_types::OpenAIMessage {
    #[inline]
    fn as_message(&self) -> &openproxy_types::OpenAIMessage {
        self
    }
}

/// Resolve the adapter for `provider_id` for this request, pinning the first
/// resolution so every consumer observes the same instance.
///
/// The pin is memoized in `PipelineRequest::pinned_adapters`: a second call
/// returns the very same `Arc`, even if `adapters` was refreshed in between.
/// Because the map lives on the request and is shared through `Arc`, retries
/// and races that clone the request reuse the decision instead of forking it.
pub(crate) fn pinned_adapter(
    req: &PipelineRequest,
    adapters: &[ProviderAdapterEnum],
    provider_id: &ProviderId,
) -> Option<Arc<ProviderAdapterEnum>> {
    let mut pins = req.pinned_adapters.lock();
    if let Some(existing) = pins.get(provider_id) {
        return Some(Arc::clone(existing));
    }
    let source = adapters.iter().find(|a| a.id() == provider_id)?;
    let pinned = Arc::new(source.pinned_for_request());
    pins.insert(provider_id.clone(), Arc::clone(&pinned));
    Some(pinned)
}
