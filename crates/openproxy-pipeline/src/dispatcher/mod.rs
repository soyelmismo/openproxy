//! Orquestador del dispatcher upstream. Compone los submódulos por
//! responsabilidad: `rotation`, `proxy`, `fail`, `stream`, `unary`, `horde`.
//! Esta fachada es la única ruta de entrada para `dispatch_upstream`,
//! usado por `stages/target.rs`.

use crate::PipelineResult;
use openproxy_adapters::upstream::UpstreamRequest;
use std::sync::Arc;
use std::sync::atomic::Ordering;

pub(crate) mod fail;
pub(super) mod horde;
pub(super) mod proxy;
pub(super) mod rotation;
pub(super) mod stream;
mod stream_outcomes;
#[cfg(test)]
#[path = "../../tests/unit/dispatcher__stream_tests/mod.rs"]
mod stream_tests;
#[cfg(test)]
#[path = "../../tests/unit/dispatcher__tests.rs"]
mod tests;
pub(super) mod translation;
pub mod types;
pub(super) mod unary;

pub(crate) use rotation::matches_proxy_rotation_errors;
pub(crate) use types::{DispatchParams, StreamFailureContext};

#[derive(Clone)]
pub struct UpstreamDispatcher {
    pub(crate) conn: Arc<parking_lot::Mutex<rusqlite::Connection>>,
    pub(crate) config: crate::PipelineConfig,
    pub(crate) tracker: crate::usage_tracker::UsageTracker,
    pub(crate) record_bodies_and_headers: Arc<std::sync::atomic::AtomicBool>,
    pub message_threads: Option<Arc<crate::message_threads::MessageThreadRegistry>>,
}

pub trait Dispatcher: Send + Sync {
    fn is_recording(&self) -> bool;
}

impl Dispatcher for UpstreamDispatcher {
    fn is_recording(&self) -> bool {
        self.record_bodies_and_headers()
    }
}

impl UpstreamDispatcher {
    pub(crate) fn async_repo(&self) -> Arc<dyn crate::repository::AsyncPipelineRepository> {
        Arc::new(crate::repository::BlockingPipelineRepository::new(
            Arc::clone(&self.tracker.repo),
        ))
    }

    pub(crate) fn new(
        conn: Arc<parking_lot::Mutex<rusqlite::Connection>>,
        config: crate::PipelineConfig,
        tracker: crate::usage_tracker::UsageTracker,
        record_bodies_and_headers: Arc<std::sync::atomic::AtomicBool>,
    ) -> Self {
        Self {
            conn,
            config,
            tracker,
            record_bodies_and_headers,
            message_threads: None,
        }
    }

    pub(crate) fn record_bodies_and_headers(&self) -> bool {
        self.record_bodies_and_headers.load(Ordering::Relaxed)
    }

    /// Un fallo de resolución de proxy devuelve el `PipelineResult` de
    /// fallo ya registrado en `Box`.
    async fn setup_upstream_request_and_context<'a>(
        &self,
        params: &mut types::DispatchParams<'a>,
    ) -> Result<(types::DispatchContext<'a>, UpstreamRequest), Box<PipelineResult>> {
        let mut dctx = types::DispatchContext {
            attempt: params.attempt,
            race_size: params.race_size,
            started: params.started,
            model: params.model,
            proxy_url: None,
            proxy_status: None,
        };

        let mut upstream_request = UpstreamRequest::post_json(
            params.url.to_string(),
            std::mem::take(&mut params.body_bytes),
        );
        // Security (audit H-3): the per-provider loopback opt-in travels on
        // the request itself; there is no process-wide knob.
        upstream_request.allow_loopback = params.allow_loopback;
        match self
            .resolve_and_assign_proxy(&params.req, params.target)
            .await
        {
            Ok((proxy_url, proxy_status)) => {
                upstream_request.proxy = proxy_url.clone();
                upstream_request.proxy_status = proxy_status.clone();
                dctx.proxy_url = proxy_url;
                dctx.proxy_status = proxy_status;
                Ok((dctx, upstream_request))
            }
            Err(e) => {
                let fail_result = self
                    .record_and_fail(
                        params.req.clone(),
                        params.combo,
                        params.target,
                        dctx.fail_ctx_code(&e, None, None, e.http_status()),
                    )
                    .await;
                Err(Box::new(fail_result))
            }
        }
    }

    async fn dispatch_by_stream_mode(
        &self,
        params: types::DispatchParams<'_>,
        dctx: types::DispatchContext<'_>,
        upstream_request: UpstreamRequest,
    ) -> PipelineResult {
        if params.is_streaming && params.req.stream_sink.is_some() {
            self.dispatch_upstream_streaming(types::StreamDispatchParams {
                target: params.target,
                combo: params.combo,
                req: params.req,
                model: params.model,
                target_format: params.target_format,
                resolved_timeouts: params.resolved_timeouts,
                idle_ceiling_ms: params.idle_ceiling_ms,
                started: params.started,
                attempt: params.attempt,
                race_size: params.race_size,
                trace_id: params.trace_id,
                upstream_request,
            })
            .await
        } else {
            self.dispatch_upstream_non_streaming(params, dctx, upstream_request)
                .await
        }
    }

    pub(crate) async fn dispatch_upstream(
        &self,
        mut params: types::DispatchParams<'_>,
    ) -> PipelineResult {
        let (dctx, mut upstream_request) =
            match self.setup_upstream_request_and_context(&mut params).await {
                Ok(res) => res,
                Err(err_res) => return *err_res,
            };

        if horde::is_horde_vision_request(params.target, params.model, &params.req) {
            return self
                .dispatch_horde_vision(params, dctx, upstream_request)
                .await;
        }

        upstream_request.is_streaming = params.is_streaming;
        unary::populate_upstream_headers(&mut upstream_request, params.headers);
        unary::ensure_streaming_accept(&mut upstream_request);

        self.dispatch_by_stream_mode(params, dctx, upstream_request)
            .await
    }

    pub(super) fn record_claude_message_thread(
        &self,
        req: &crate::PipelineRequest,
        target: &openproxy_types::combos::ComboTarget,
        message_id: &str,
    ) {
        if req.zdr {
            return;
        }
        if let Some(registry) = self.message_threads.as_ref()
            && let Some(api_key_id) = req.api_key_id
            && target.provider_id.as_str() == "claude-code"
            && req.active_system_prefix.is_none()
        {
            let canonical = crate::stages::target_headers::session::resolve_canonical_session(
                &req.request_headers,
                &req.openai_request,
            );
            let key = crate::message_threads::MessageThreadKey::new(
                api_key_id,
                target.account_id,
                canonical,
            );
            registry.record_success(
                key,
                Some(target.id),
                &req.openai_request.messages,
                message_id,
            );
        }
    }
}

pub(crate) fn build_request_cancel_token(
    req: &crate::PipelineRequest,
) -> openproxy_adapters::upstream::CancellationToken {
    if let Some(rc) = req.race_cancel.as_ref() {
        openproxy_adapters::upstream::CancellationToken::from_watch_and_token(
            tokio::sync::watch::Receiver::clone(&req.client_disconnected),
            rc,
        )
    } else {
        openproxy_adapters::upstream::CancellationToken::from_watch(
            tokio::sync::watch::Receiver::clone(&req.client_disconnected),
        )
    }
}
