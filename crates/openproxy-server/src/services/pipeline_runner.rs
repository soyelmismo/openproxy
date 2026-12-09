//! Pipeline runner service helper.
//!
//! Encapsulates:
//! 1. Constructing a [`Pipeline`] instance from [`AppState`].
//! 2. Preparing a [`PipelineRequest`] along with watchdog timers, cancellation
//!    channels, and streaming channels.

use axum::http::HeaderMap;
use bytes::Bytes;
use openproxy_pipeline::redact::redact_sensitive_headers;
use openproxy_pipeline::{Pipeline, PipelineConfig, PipelineRequest, StreamSink};
use openproxy_types::combos::{Combo, ComboTarget};
use openproxy_types::ids::{ApiKeyId, ComboId, RequestId, TraceId};
use openproxy_types::{CancelReason, EndpointKind, OpenAIRequest, TargetFormat};
use std::sync::Arc;
use tokio::sync::{mpsc, oneshot, watch};
use tokio_stream::wrappers::ReceiverStream;

use crate::{
    disconnect::CancelWatch,
    error::ApiError,
    middleware::{auth::ValidatedApiToken, routing::ResolvedRoute},
    state::AppState,
};

pub struct PreparedPipelineRequest {
    pub req: PipelineRequest,
    pub done_tx: oneshot::Sender<()>,
    pub stream_rx: mpsc::Receiver<Bytes>,
}

pub struct PrepareFromHandlerParams<'a> {
    pub state: &'a AppState,
    pub headers: &'a HeaderMap,
    pub cancel_watch: Option<axum::Extension<CancelWatch>>,
    pub auth_token: Option<ValidatedApiToken>,
    pub resolved_route: ResolvedRoute,
    pub raw_request_body: Bytes,
    pub endpoint_kind: EndpointKind,
}

pub struct PrepareRequestParams<'a> {
    pub state: &'a AppState,
    pub headers: &'a HeaderMap,
    pub cancel: CancelWatch,
    pub openai_req: Arc<OpenAIRequest>,
    pub raw_request_body: Bytes,
    pub api_key_id: Option<ApiKeyId>,
    pub combo_id: ComboId,
    pub combo_override: Option<Combo>,
    pub targets_override: Option<Vec<ComboTarget>>,
    pub endpoint_kind: EndpointKind,
    pub zdr: bool,
}

static EMPTY_REQUEST_HEADERS: std::sync::LazyLock<Arc<std::collections::BTreeMap<String, String>>> =
    std::sync::LazyLock::new(|| Arc::new(std::collections::BTreeMap::new()));

pub struct PipelineRunner;

impl PipelineRunner {
    /// Prepare pipeline and request from handler parameters, consolidating
    /// cancellation watch unpacking, api key id extraction, pipeline building,
    /// and request preparation.
    pub fn prepare_from_handler(
        params: PrepareFromHandlerParams<'_>,
    ) -> (Pipeline, PreparedPipelineRequest) {
        let cancel = params
            .cancel_watch
            .map(|axum::Extension(cw)| cw)
            .unwrap_or_default();
        let api_key_id = params.auth_token.as_ref().map(|r| r.key_id);
        let zdr = params.auth_token.as_ref().is_some_and(|r| r.key.zdr);
        let pipeline = Self::build_pipeline(params.state);
        let prepared = Self::prepare_request(PrepareRequestParams {
            state: params.state,
            headers: params.headers,
            cancel,
            openai_req: params.resolved_route.openai_req,
            raw_request_body: params.raw_request_body,
            api_key_id,
            combo_id: params.resolved_route.combo_id,
            combo_override: params.resolved_route.combo_override,
            targets_override: params.resolved_route.targets_override,
            endpoint_kind: params.endpoint_kind,
            zdr,
        });
        (pipeline, prepared)
    }
    /// Build a configured [`Pipeline`] from the current [`AppState`].
    pub fn build_pipeline(state: &AppState) -> Pipeline {
        let config = PipelineConfig {
            defaults: openproxy_pipeline::timeouts::Timeouts::from_config(&state.timeouts()),
            racing: state.config().racing.clone(),
            retries: state.config().retries,
            max_attempts: state.config().retries.max_attempts,
            master_key: Arc::clone(state.master_key()),
            adapters: state.adapters(),
            cooldown_secs: state.config().cooldown.cooldown_secs,
            cooldown_max_secs: state.config().cooldown.max_secs,
            cooldown_factor: state.config().cooldown.factor,
            upstream_client: Arc::clone(state.upstream_client()),
            oauth_provider_registry: Some(state.oauth_provider_registry()),
            compression_mode: state.compression_mode(),
            idle_chunk_retryable: state.idle_chunk_retryable(),
            quota_protection: state.quota_protection(),
            pii_config: {
                let pii_cfg = state.pii_config_arc();
                if pii_cfg.pii_enabled {
                    (*pii_cfg).clone()
                } else {
                    openproxy_types::config::PiiConfig {
                        pii_enabled: false,
                        pii_reversible: pii_cfg.pii_reversible,
                        pii_redact_logs: pii_cfg.pii_redact_logs,
                        pii_entities: Vec::new(),
                    }
                }
            },
            modality_routing: state.modality_routing(),
            error_masking: state.error_masking(),
            background_tx: state.background_tx(),
        };
        let services = openproxy_pipeline::PipelineServices {
            record_bodies_and_headers: state.record_bodies_and_flags(),
            selection_registry: state.selection_registry(),
            circuit_breaker: state.circuit_breaker(),
            predictive_limiter: state.predictive_limiter(),
            session_affinity: state.session_affinity(),
            message_threads: state.message_threads(),
        };
        Pipeline::with_db_pool_services(state.db_pool().as_ref().clone(), config, services)
            .with_journal_coordinator(Arc::clone(state.usage_worker().coordinator()))
    }

    /// Calculate watchdog budget in milliseconds respecting `x-request-deadline-ms` header.
    pub fn calculate_watchdog_budget(headers: &HeaderMap) -> Option<u64> {
        headers
            .get("x-request-deadline-ms")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<u64>().ok())
            .filter(|ms| *ms > 0)
    }

    /// Spawn a background task that sends a watchdog timeout cancel reason if
    /// `done_rx` is not notified before `budget_ms` elapses.
    pub fn spawn_watchdog(
        done_rx: oneshot::Receiver<()>,
        watchdog_tx: watch::Sender<Option<CancelReason>>,
        budget_ms: u64,
    ) {
        tokio::spawn(async move {
            tokio::select! {
                _ = done_rx => {}
                () = tokio::time::sleep(std::time::Duration::from_millis(budget_ms)) => {
                    tracing::warn!(
                        budget_ms,
                        "watchdog timer fired — cancelling pipeline (this is a total-budget timeout, NOT a client disconnect)"
                    );
                    let _ = watchdog_tx.send(Some(CancelReason::WatchdogTimeout));
                }
            }
        });
    }

    /// Prepare a [`PipelineRequest`] and wire watchdog + cancellation + streaming sinks.
    pub fn prepare_request(params: PrepareRequestParams<'_>) -> PreparedPipelineRequest {
        let PrepareRequestParams {
            state,
            headers,
            cancel,
            openai_req,
            mut raw_request_body,
            api_key_id,
            combo_id,
            combo_override,
            targets_override,
            endpoint_kind,
            zdr,
        } = params;
        let request_id = RequestId::new();
        let trace_id = TraceId::new();

        let watchdog_budget_ms = Self::calculate_watchdog_budget(headers);
        let (tx, rx) = mpsc::channel(16);
        let CancelWatch {
            tx: watchdog_tx,
            rx: client_disconnected,
        } = cancel;

        let stream_sink = if openai_req.stream {
            Some(StreamSink::direct(tx))
        } else {
            Some(StreamSink::Discard)
        };

        let (done_tx, done_rx) = oneshot::channel::<()>();
        if let Some(budget_ms) = watchdog_budget_ms {
            Self::spawn_watchdog(done_rx, watchdog_tx, budget_ms);
        }

        let effective_recording = state.is_recording() && !zdr;
        if zdr {
            openproxy_types::zdr::zeroize_bytes_if_unique(&mut raw_request_body);
        }

        let req = PipelineRequest {
            request_id,
            trace_id,
            combo_id,
            openai_request: openai_req,
            client_disconnected,
            stream_sink,
            api_key_id,
            combo_override,
            targets_override,
            request_headers: if effective_recording {
                Arc::new(redact_sensitive_headers(headers))
            } else {
                Arc::clone(&EMPTY_REQUEST_HEADERS)
            },
            request_body_json: effective_recording.then_some(raw_request_body),
            race_cancelled: false,
            race_cancel: None,
            endpoint_kind,
            compressed_messages: Arc::new(std::sync::OnceLock::new()),
            active_system_prefix: None,
            pii_session: Arc::new(parking_lot::Mutex::new(None)),
            compression_stats: Arc::new(parking_lot::Mutex::new(None)),
            proxy_override: None,
            pinned_adapters: Default::default(),
            zdr,
        };

        PreparedPipelineRequest {
            req,
            done_tx,
            stream_rx: rx,
        }
    }

    /// Spawn pipeline execution and enqueue any terminal error in its data FIFO.
    /// Spawn the pipeline and wait until at least one meaningful token chunk arrives
    /// before committing an HTTP 200 SSE response.
    ///
    /// - If the pipeline fails before any real token is emitted (even if empty
    ///   keepalive or role-only header deltas arrived first), returns `Err(ApiError)`
    ///   so Axum replies with the true HTTP status (`429`/`503`/`502`/`400`) instead
    ///   of committing a false HTTP `200 OK` SSE stream with an embedded error frame.
    /// - Once the first real token arrives, returns `Ok(PrefixedReceiverStream)`
    ///   replaying any buffered leading frames in exact FIFO order followed by the
    ///   live upstream stream. Any error occurring *after* commit is delivered as a
    ///   terminal SSE error frame on the already-open stream.
    pub async fn spawn_streaming_bridge(
        pipeline: Pipeline,
        req: PipelineRequest,
        done_tx: oneshot::Sender<()>,
        stream_rx: mpsc::Receiver<Bytes>,
        target_format: TargetFormat,
    ) -> Result<PrefixedReceiverStream, ApiError> {
        if let Some(sink) = req.stream_sink.as_ref() {
            sink.set_client_format(target_format);
        }
        let zdr = req.zdr;
        let error_sink = req.stream_sink.clone();
        let (pre_stream_err_tx, mut pre_stream_err_rx) =
            oneshot::channel::<openproxy_types::CoreError>();

        tokio::spawn(async move {
            let mut result = pipeline.run(req).await;
            if zdr && let Some(ref mut resp) = result.final_response {
                openproxy_types::zdr::zeroize_openai_response(resp);
            }
            if let Some(err) = result.error {
                // If the handler is still waiting for the first real token, hand the
                // structured error back so it can return the true HTTP status code.
                // If the receiver was already dropped (HTTP 200 committed), emit the
                // terminal SSE error frame on the existing FIFO sink.
                if let Err(err) = pre_stream_err_tx.send(err) {
                    let frame = ApiError(err).to_sse_error_frame(target_format);
                    if let Some(sink) = error_sink {
                        let _ = sink.send_terminal_error(frame).await;
                    }
                }
            }
            let _ = done_tx.send(());
        });

        const MAX_PRE_TOKEN_BUFFERED_CHUNKS: usize = 16;
        let mut guard = PreCommitStreamGuard::new(stream_rx, zdr);

        loop {
            tokio::select! {
                biased;
                maybe_chunk = guard.recv() => {
                    match maybe_chunk {
                        Some(mut chunk) => {
                            // Drop pure SSE keepalive comments before commit so they never
                            // fill the buffer or commit HTTP 200 prematurely.
                            if openproxy_pipeline::sse::sse_chunk_is_comment_only(&chunk) {
                                if zdr {
                                    openproxy_types::zdr::zeroize_bytes_if_unique(&mut chunk);
                                }
                                continue;
                            }
                            let is_token = openproxy_pipeline::sse::sse_chunk_has_meaningful_token_for_format(
                                &chunk,
                                target_format,
                            );
                            if is_token {
                                guard.pending.push_back(chunk);
                                // Atomically close the pre-stream error channel and rescue any
                                // error already queued before the worker observes channel closure.
                                pre_stream_err_rx.close();
                                let trailing = pre_stream_err_rx
                                    .try_recv()
                                    .ok()
                                    .map(|err| ApiError(err).to_sse_error_frame(target_format));
                                return Ok(guard.into_stream(trailing));
                            }
                            // Non-token metadata/role chunk: bound memory without committing 200.
                            guard.push_bounded(chunk, MAX_PRE_TOKEN_BUFFERED_CHUNKS, true);
                        }
                        None => {
                            // Pipeline closed the sink before any meaningful token arrived.
                            // Await `pre_stream_err_rx` so we never miss a structured error
                            // still in flight from the spawned task.
                            if let Ok(err) = pre_stream_err_rx.await {
                                return Err(ApiError(err));
                            }
                            return Err(ApiError(openproxy_types::CoreError::upstream(
                                502,
                                "stream",
                                "",
                                "upstream closed stream without meaningful tokens",
                            )));
                        }
                    }
                }
                err_res = &mut pre_stream_err_rx => {
                    // Drain any chunks already queued in the FIFO before deciding whether
                    // a meaningful token was produced prior to the error.
                    let mut saw_token = false;
                    while let Some(mut chunk) = guard.try_recv() {
                        if !saw_token && openproxy_pipeline::sse::sse_chunk_is_comment_only(&chunk) {
                            if zdr {
                                openproxy_types::zdr::zeroize_bytes_if_unique(&mut chunk);
                            }
                            continue;
                        }
                        if openproxy_pipeline::sse::sse_chunk_has_meaningful_token_for_format(
                            &chunk,
                            target_format,
                        ) {
                            saw_token = true;
                        }
                        guard.push_bounded(chunk, MAX_PRE_TOKEN_BUFFERED_CHUNKS, !saw_token);
                    }
                    match err_res {
                        Ok(err) => {
                            if saw_token {
                                let frame = ApiError(err).to_sse_error_frame(target_format);
                                return Ok(guard.into_stream(Some(frame)));
                            }
                            return Err(ApiError(err));
                        }
                        Err(_) => {
                            if saw_token {
                                return Ok(guard.into_stream(None));
                            }
                            return Err(ApiError(openproxy_types::CoreError::upstream(
                                502,
                                "stream",
                                "",
                                "upstream closed stream without meaningful tokens",
                            )));
                        }
                    }
                }
            }
        }
    }
}

struct PreCommitStreamGuard {
    pending: std::collections::VecDeque<Bytes>,
    stream_rx: Option<mpsc::Receiver<Bytes>>,
    zdr: bool,
}

impl PreCommitStreamGuard {
    fn new(stream_rx: mpsc::Receiver<Bytes>, zdr: bool) -> Self {
        Self {
            pending: std::collections::VecDeque::new(),
            stream_rx: Some(stream_rx),
            zdr,
        }
    }

    async fn recv(&mut self) -> Option<Bytes> {
        match self.stream_rx.as_mut() {
            Some(rx) => rx.recv().await,
            None => None,
        }
    }

    fn try_recv(&mut self) -> Option<Bytes> {
        self.stream_rx.as_mut().and_then(|rx| rx.try_recv().ok())
    }

    fn push_bounded(&mut self, chunk: Bytes, max_chunks: usize, allow_evict: bool) {
        if allow_evict
            && self.pending.len() >= max_chunks
            && let Some(mut evicted) = self.pending.pop_front()
            && self.zdr
        {
            openproxy_types::zdr::zeroize_bytes_if_unique(&mut evicted);
        }
        self.pending.push_back(chunk);
    }

    fn into_stream(mut self, trailing: Option<Bytes>) -> PrefixedReceiverStream {
        let prefix = std::mem::take(&mut self.pending);
        let zdr = self.zdr;
        self.zdr = false;
        let rest = match self.stream_rx.take() {
            Some(rx) => ReceiverStream::new(rx),
            None => {
                let (_tx, empty_rx) = mpsc::channel(1);
                ReceiverStream::new(empty_rx)
            }
        };
        PrefixedReceiverStream {
            prefix,
            rest,
            trailing,
            zdr,
        }
    }
}

impl Drop for PreCommitStreamGuard {
    fn drop(&mut self) {
        if self.zdr {
            for chunk in &mut self.pending {
                openproxy_types::zdr::zeroize_bytes_if_unique(chunk);
            }
            self.pending.clear();
            if let Some(mut rx) = self.stream_rx.take() {
                rx.close();
                while let Ok(mut chunk) = rx.try_recv() {
                    openproxy_types::zdr::zeroize_bytes_if_unique(&mut chunk);
                }
            }
        }
    }
}

/// Stream that replays buffered pre-commit SSE frames in FIFO order, then yields
/// live frames from [`ReceiverStream`], and optionally emits a trailing frame.
pub struct PrefixedReceiverStream {
    prefix: std::collections::VecDeque<Bytes>,
    rest: ReceiverStream<Bytes>,
    trailing: Option<Bytes>,
    zdr: bool,
}

impl PrefixedReceiverStream {
    #[cfg(test)]
    pub(crate) fn from_parts_for_test(
        prefix: std::collections::VecDeque<Bytes>,
        rest: mpsc::Receiver<Bytes>,
        trailing: Option<Bytes>,
        zdr: bool,
    ) -> Self {
        Self {
            prefix,
            rest: ReceiverStream::new(rest),
            trailing,
            zdr,
        }
    }
}

impl Drop for PrefixedReceiverStream {
    fn drop(&mut self) {
        if self.zdr {
            for chunk in &mut self.prefix {
                openproxy_types::zdr::zeroize_bytes_if_unique(chunk);
            }
            self.prefix.clear();
            if let Some(mut trailing) = self.trailing.take() {
                openproxy_types::zdr::zeroize_bytes_if_unique(&mut trailing);
            }
            let rx = self.rest.as_mut();
            rx.close();
            while let Ok(mut chunk) = rx.try_recv() {
                openproxy_types::zdr::zeroize_bytes_if_unique(&mut chunk);
            }
        }
    }
}

impl futures::stream::Stream for PrefixedReceiverStream {
    type Item = Bytes;

    fn poll_next(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Self::Item>> {
        let this = self.get_mut();
        if let Some(chunk) = this.prefix.pop_front() {
            if this.prefix.is_empty() {
                this.prefix = std::collections::VecDeque::new();
            }
            return std::task::Poll::Ready(Some(chunk));
        }
        match std::pin::Pin::new(&mut this.rest).poll_next(cx) {
            std::task::Poll::Ready(Some(chunk)) => std::task::Poll::Ready(Some(chunk)),
            std::task::Poll::Ready(None) => std::task::Poll::Ready(this.trailing.take()),
            std::task::Poll::Pending => std::task::Poll::Pending,
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/services__pipeline_runner_tests.rs"]
mod tests;
