//! Unary response lifecycle: body collection with deadline and the
//! success accounting (`record_non_streaming_success`). Split from
//! `dispatcher/unary.rs` to keep each file under the LOC invariant.

use super::super::UpstreamDispatcher;
use super::super::types::{DispatchContext, DispatchParams, NonStreamingSuccessArgs};
use crate::PipelineResult;
use openproxy_adapters::upstream::UpstreamError;
use openproxy_types::error::CoreError;
use std::time::Instant;

impl UpstreamDispatcher {
    /// Lee el body con deadline total desde `params.started`. Un status
    /// non-2xx acota el read a 5s para no penalizar los retries.
    pub(crate) async fn collect_non_streaming_body(
        &self,
        response: openproxy_adapters::upstream::UpstreamResponse,
        status_code: u16,
        params: &DispatchParams<'_>,
        dctx: &DispatchContext<'_>,
        connect_and_send_ms: u64,
        ttft_ms: u64,
    ) -> Result<bytes::Bytes, Box<PipelineResult>> {
        let non_streaming_body_deadline = params.started
            + std::time::Duration::from_millis(params.resolved_timeouts.total.as_millis() as u64);
        let mut remaining = non_streaming_body_deadline
            .checked_duration_since(Instant::now())
            .unwrap_or(std::time::Duration::ZERO);

        if !(200..300).contains(&status_code) {
            remaining = std::cmp::min(remaining, std::time::Duration::from_secs(5));
        }

        match tokio::time::timeout(remaining, response.collect()).await {
            Ok(Ok(b)) => Ok(b),
            Ok(Err(UpstreamError::Cancel)) => {
                tracing::warn!(
                    combo_id = params.combo.id.0,
                    target_id = params.target.id.0,
                    provider = %params.target.provider_id,
                    elapsed_ms = params.started.elapsed().as_millis() as u64,
                    "client cancelled during upstream body read; aborting attempt"
                );
                // El watchdog de rotación cancela el intento antes de emitir
                // nada: se propaga su razón en vez de asumir desconexión del
                // cliente, que penalizaría la salud del upstream con un 499.
                let reason = params
                    .req
                    .client_disconnected
                    .borrow()
                    .unwrap_or(openproxy_types::CancelReason::ClientDisconnected);
                let err = CoreError::Cancelled(reason);
                Err(Box::new(
                    self.record_and_fail(
                        params.req.clone(),
                        params.combo,
                        params.target,
                        dctx.fail_ctx_code(
                            &err,
                            Some(connect_and_send_ms),
                            Some(ttft_ms),
                            err.http_status(),
                        ),
                    )
                    .await,
                ))
            }
            Ok(Err(UpstreamError::Timeout(phase))) => {
                let err = CoreError::UpstreamTimeout {
                    phase: phase.as_str().to_string(),
                    ms: params.started.elapsed().as_millis() as u64,
                };
                Err(Box::new(
                    self.record_and_fail(
                        params.req.clone(),
                        params.combo,
                        params.target,
                        dctx.fail_ctx_code(
                            &err,
                            Some(connect_and_send_ms),
                            Some(ttft_ms),
                            err.http_status(),
                        ),
                    )
                    .await,
                ))
            }
            other => {
                self.check_and_trigger_proxy_rotation(
                    &params.target.provider_id,
                    params.target.account_id,
                    params
                        .req
                        .proxy_override
                        .as_ref()
                        .map(|(pid, _)| pid.as_str()),
                    super::super::rotation::ProxyRotationTrigger::ConnectError,
                    None,
                )
                .await;
                let err = match other {
                    Ok(Err(e)) => CoreError::UpstreamConnection(format!("read upstream body: {e}")),
                    Err(_elapsed) => {
                        let elapsed = params.started.elapsed().as_millis() as u64;
                        tracing::warn!(
                            combo_id = params.combo.id.0,
                            target_id = params.target.id.0,
                            provider = %params.target.provider_id,
                            elapsed_ms = elapsed,
                            "non-streaming body read exceeded total_ms; aborting attempt"
                        );
                        CoreError::UpstreamTimeout {
                            phase: "total (config: total_ms)".to_string(),
                            ms: elapsed,
                        }
                    }
                    Ok(Ok(_)) => unreachable!(),
                };
                Err(Box::new(
                    self.record_and_fail(
                        params.req.clone(),
                        params.combo,
                        params.target,
                        dctx.fail_ctx_code(
                            &err,
                            Some(connect_and_send_ms),
                            Some(ttft_ms),
                            err.http_status(),
                        ),
                    )
                    .await,
                ))
            }
        }
    }

    /// El builder de usage es no-fatal: un fallo se loguea como warn y
    /// devuelve `usage_tuple=None`.
    pub(crate) async fn record_non_streaming_success(
        &self,
        params: DispatchParams<'_>,
        dctx: &DispatchContext<'_>,
        args: NonStreamingSuccessArgs,
    ) -> PipelineResult {
        let total_ms_now = params.started.elapsed().as_millis() as u64;

        self.record_claude_message_thread(&params.req, params.target, &args.openai_response.id);

        let effective_recording = self.tracker.is_recording() && !params.req.zdr;
        let request_headers_btm = if effective_recording {
            Some(crate::redact::redact_btreemap_sensitive(
                params
                    .headers
                    .iter()
                    .map(|(k, v)| (k.to_owned(), v.to_owned()))
                    .collect::<std::collections::BTreeMap<String, String>>(),
            ))
        } else {
            None
        };
        let is_client_response = !params.req.race_cancelled;
        let usage_tuple = self
            .record_success_usage(super::super::stream_outcomes::SuccessUsageRecordArgs {
                req: params.req,
                combo: params.combo,
                target: params.target,
                model: params.model,
                dctx,
                connect_and_send_ms: args.connect_and_send_ms,
                ttft_ms: Some(args.ttft_ms),
                chunk_gap_ms: None,
                total_ms: total_ms_now,
                status_code: args.status_code,
                attempt: params.attempt,
                race_size: params.race_size,
                trace_id: params.trace_id,
                usage_fill: args.usage_fill,
                primary_usage: args.recorded_usage.as_ref(),
                fallback_usage: None,
                response_body_json: if effective_recording {
                    args.response_body_raw
                } else {
                    None
                },
                request_headers: request_headers_btm,
                response_headers: if effective_recording {
                    args.response_headers
                } else {
                    None
                },
                is_streaming: false,
                stream_complete: true,
                client_response: is_client_response,
                stop_reason: None,
            })
            .await;

        PipelineResult {
            status_code: args.status_code,
            error: None,
            final_response: Some(args.openai_response),
            attempts: params.attempt,
            usage_tuple,
        }
    }
}
