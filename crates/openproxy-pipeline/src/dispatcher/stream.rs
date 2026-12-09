//! Dispatch streaming SSE: del pre-flight disconnect check a
//! `record_streaming_success`. Contiene `dispatch_upstream_streaming` y los
//! helpers de fallo (`fail_stream_*`, `fail_on_sink_send_error`).

use super::UpstreamDispatcher;
use super::types::{
    DispatchContext, StreamDispatchParams, StreamFailureContext, StreamingNon2xxArgs,
    StreamingSuccessArgs,
};
use crate::PipelineResult;
use crate::streaming_state::StreamingState;
use openproxy_adapters::upstream::UpstreamRequest;
use openproxy_types::error::CoreError;
use std::time::Instant;

impl UpstreamDispatcher {
    pub(super) async fn dispatch_upstream_streaming(
        &self,
        params: StreamDispatchParams<'_>,
    ) -> PipelineResult {
        let StreamDispatchParams {
            target,
            combo,
            req,
            model,
            target_format,
            resolved_timeouts,
            started,
            attempt,
            race_size,
            trace_id,
            upstream_request,
        } = params;
        let zdr = req.zdr;
        let upstream_request =
            crate::zdr_guard::ZdrUpstreamRequestGuard::new(upstream_request, zdr);
        let req_proxy_url = upstream_request.as_ref().and_then(|r| r.proxy.clone());
        let req_proxy_status = upstream_request
            .as_ref()
            .and_then(|r| r.proxy_status.clone());
        let request_body_len = upstream_request
            .as_ref()
            .and_then(|r| r.body.as_ref())
            .map_or(0, bytes::Bytes::len);
        let dctx = DispatchContext {
            attempt,
            race_size,
            started,
            model,
            proxy_url: req_proxy_url.clone(),
            proxy_status: req_proxy_status.clone(),
        };

        let Some(sink) = req.stream_sink.as_ref() else {
            drop(upstream_request);
            return self
                .record_and_fail(
                    req,
                    combo,
                    target,
                    dctx.fail_ctx_code(
                        &CoreError::Internal(
                            "dispatch_upstream_streaming called without stream_sink".into(),
                        ),
                        None,
                        None,
                        500,
                    ),
                )
                .await;
        };

        let send_start = Instant::now();
        if let Some(fail_res) = self
            .check_preflight_stream_disconnect(&req, combo, target, &dctx, send_start)
            .await
        {
            drop(upstream_request);
            return fail_res;
        }

        let cancel_token = super::build_request_cancel_token(&req);
        let req_body_guard = upstream_request.body_guard();
        let Some(raw_upstream_request) = upstream_request.take() else {
            let err = CoreError::Internal("zdr upstream request guard already consumed".into());
            return self
                .record_and_fail(
                    req,
                    combo,
                    target,
                    dctx.fail_ctx_code(&err, None, None, err.http_status()),
                )
                .await;
        };
        let result = self
            .config
            .upstream_client
            .call(
                raw_upstream_request,
                openproxy_adapters::upstream::TimeoutProfile::Custom(
                    resolved_timeouts.as_resolved(),
                ),
                cancel_token,
            )
            .await;
        drop(req_body_guard);
        let connect_and_send_ms = send_start.elapsed().as_millis() as u64;

        let response = match result {
            Ok(r) => r,
            Err(err) => {
                return self
                    .handle_upstream_error(err, req, combo, target, &dctx, connect_and_send_ms)
                    .await;
            }
        };

        let status_code = response.status.as_u16();
        if !(200..300).contains(&status_code) {
            return self
                .handle_streaming_non_2xx(
                    StreamingNon2xxArgs {
                        response,
                        status_code,
                        req,
                        combo,
                        target,
                        connect_and_send_ms,
                    },
                    &dctx,
                )
                .await;
        }

        let mut chunk_id = String::with_capacity(48);
        use std::fmt::Write;
        let _ = write!(&mut chunk_id, "chatcmpl-{}", uuid::Uuid::new_v4());

        let created = chrono::Utc::now().timestamp() as u64;
        let model_name = model.model_id.as_str();

        openproxy_types::emit_stage_event!(
            request_id: req.request_id,
            trace_id: trace_id,
            stage: "waiting_ttft",
            elapsed_ms: started.elapsed().as_millis() as u64,
            api_key_id: req.api_key_id,
            session_hash: crate::session_affinity::SessionAffinityRegistry::extract_session_hash(&req),
            connect_ms: connect_and_send_ms,
            status_code: status_code,
        );

        let mut stream = response.body;
        let needs_accumulator = (self.tracker.is_recording() && !req.zdr)
            || matches!(sink, crate::race_sink::StreamSink::Discard);
        let mut state = StreamingState::new_with_zdr(needs_accumulator, zdr);
        if self.config.pii_config.pii_enabled
            && self.config.pii_config.pii_reversible
            && let Some(ref session) = *req.pii_session.lock()
            && !session.is_empty()
        {
            state.pii_stage = Some(crate::pii::PiiRestorationStage::new(session));
        }
        if target.provider_id.as_str() == "claude-code" {
            state.tool_name_restore = crate::claude_tool_names::build_restore_map(&req);
        }

        // Prepaid streaming: commit the conservative quote and the delivery
        // flag with the first client-visible chunk (see `StreamSink`). The
        // guard is attached before the loop; the quote is re-checked here so a
        // price or balance change between formatting and 2xx is not ignored.
        let guard = match crate::credit_budget::stream_guard(
            std::sync::Arc::clone(&self.conn),
            &req,
            combo,
            target,
            model,
            request_body_len,
        )
        .await
        {
            Ok(guard) => guard,
            Err(error) => {
                return self
                    .record_and_fail_with_trace_id(
                        req,
                        combo,
                        target,
                        dctx.fail_ctx_code(
                            &error,
                            Some(connect_and_send_ms),
                            None,
                            error.http_status(),
                        ),
                        trace_id,
                    )
                    .await;
            }
        };
        if let Some(guard) = guard {
            sink.attach_delivery_guard(guard);
        }

        let loop_res = {
            let ctx = crate::streaming_state::StreamContext {
                req: &req,
                combo,
                target,
                model,
                target_format,
                sink,
                trace_id: &trace_id,
                chunk_id: &chunk_id,
                model_name,
                started,
                attempt,
                race_size,
                created,
                connect_and_send_ms,
                resolved_timeouts,
                proxy_url: dctx.proxy_url.clone(),
                proxy_status: dctx.proxy_status.clone(),
            };
            state.run_stream_loop(&ctx, self, &mut stream).await
        };
        match loop_res {
            Ok(crate::streaming_state::ChunkResult::Return(r)) => return *r,
            Ok(crate::streaming_state::ChunkResult::Break) => {}
            Err(e) => {
                let status_code = e.http_status();
                return self
                    .record_and_fail_with_trace_id(
                        req,
                        combo,
                        target,
                        dctx.fail_ctx_code(
                            &e,
                            Some(connect_and_send_ms),
                            state.ttft_ms,
                            status_code,
                        ),
                        trace_id,
                    )
                    .await;
            }
        }

        let client_disconnected = if state.done_sent() {
            None
        } else {
            let mut rx = tokio::sync::watch::Receiver::clone(&req.client_disconnected);
            super::fail::is_client_disconnected(&mut rx)
        };

        if let Some(_reason) = client_disconnected {
            tracing::warn!(
                combo_id = combo.id.0,
                target_id = target.id.0,
                provider = %target.provider_id,
                "client cancelled during SSE stream; aborting attempt"
            );
            let delivered_response_bytes = state.delivered_completion_chars();
            return self
                .fail_stream_client_disconnected(StreamFailureContext {
                    proxy_url: req_proxy_url,
                    proxy_status: req_proxy_status,
                    req,
                    combo,
                    target,
                    attempt,
                    race_size,
                    started,
                    model,
                    connect_ms: connect_and_send_ms,
                    ttft_ms: state.ttft_ms,
                    trace_id,
                    acc: state.acc.as_mut(),
                    chunk_id: &chunk_id,
                    created,
                    model_name,
                    delivered_response_bytes,
                })
                .await;
        }

        if !state.done_sent()
            && req
                .race_cancel
                .as_ref()
                .is_some_and(|cancel| cancel.is_cancelled())
        {
            let delivered_response_bytes = state.delivered_completion_chars();
            return self
                .fail_stream_with_error(
                    CoreError::RaceLost,
                    StreamFailureContext {
                        proxy_url: req_proxy_url,
                        proxy_status: req_proxy_status,
                        req,
                        combo,
                        target,
                        attempt,
                        race_size,
                        started,
                        model,
                        connect_ms: connect_and_send_ms,
                        ttft_ms: state.ttft_ms,
                        trace_id,
                        acc: state.acc.as_mut(),
                        chunk_id: &chunk_id,
                        created,
                        model_name,
                        delivered_response_bytes,
                    },
                    None,
                )
                .await;
        }

        // Flush any buffered normalizer/PII residuals through the same meaningful-token
        // gate before deciding whether the attempt emitted any real client tokens.
        if !state.done_sent() {
            if let Some(mut residual_json) = state.normalizer.finalize() {
                let sse_bytes = crate::sse::build_sse_frame(&residual_json);
                if zdr {
                    openproxy_types::zdr::zeroize_string(&mut residual_json);
                }
                let sse_guard = crate::zdr_guard::ZdrBytesGuard::new(sse_bytes.clone(), zdr);
                let send_res = state.send_gated(sink, sse_bytes).await;
                drop(sse_guard);
                if let Err(e) = send_res {
                    let delivered_response_bytes = state.delivered_completion_chars();
                    return self
                        .fail_on_sink_send_error(
                            e,
                            StreamFailureContext {
                                proxy_url: req_proxy_url,
                                proxy_status: req_proxy_status,
                                req,
                                combo,
                                target,
                                attempt,
                                race_size,
                                started,
                                model,
                                connect_ms: connect_and_send_ms,
                                ttft_ms: state.ttft_ms,
                                trace_id,
                                acc: state.acc.as_mut(),
                                chunk_id: &chunk_id,
                                created,
                                model_name,
                                delivered_response_bytes,
                            },
                        )
                        .await;
                }
            }
            if let Some(mut residual_json) = state.pii_stage.as_mut().and_then(|s| s.finalize()) {
                let sse_bytes = crate::sse::build_sse_frame(&residual_json);
                if zdr {
                    openproxy_types::zdr::zeroize_string(&mut residual_json);
                }
                let sse_guard = crate::zdr_guard::ZdrBytesGuard::new(sse_bytes.clone(), zdr);
                let send_res = state.send_gated(sink, sse_bytes).await;
                drop(sse_guard);
                if let Err(e) = send_res {
                    let delivered_response_bytes = state.delivered_completion_chars();
                    return self
                        .fail_on_sink_send_error(
                            e,
                            StreamFailureContext {
                                proxy_url: req_proxy_url,
                                proxy_status: req_proxy_status,
                                req,
                                combo,
                                target,
                                attempt,
                                race_size,
                                started,
                                model,
                                connect_ms: connect_and_send_ms,
                                ttft_ms: state.ttft_ms,
                                trace_id,
                                acc: state.acc.as_mut(),
                                chunk_id: &chunk_id,
                                created,
                                model_name,
                                delivered_response_bytes,
                            },
                        )
                        .await;
                }
            }
        }

        let no_client_tokens = !matches!(sink, crate::race_sink::StreamSink::Discard)
            && !state.meaningful_token_sent();
        let acc_empty = match state.acc.as_ref() {
            Some(a) => a.is_empty(),
            None => !state.light_counter.has_content,
        };
        let is_empty_stream = no_client_tokens || (acc_empty && state.stop_reason.is_none());
        if is_empty_stream {
            if zdr {
                for mut b in state.pre_token_buf.drain(..) {
                    let _ = openproxy_types::zdr::zeroize_bytes_if_unique(&mut b);
                }
            } else {
                state.pre_token_buf.clear();
            }
            let err = CoreError::UpstreamConnection(
                "streaming response was empty (no content, no reasoning, no tool_calls) — treating as error for retry".to_string(),
            );
            let mut acc = state.acc.take();
            if let Some(a) = acc.as_mut() {
                a.mark_partial();
            }
            return self
                .record_and_fail_with_trace_id_and_partial(crate::PartialFailureParams {
                    req,
                    combo,
                    target,
                    ctx: dctx.fail_ctx_code(&err, Some(connect_and_send_ms), None, 502),
                    trace_id,
                    acc: acc.as_ref(),
                    chunk_id: Some(&chunk_id),
                    created,
                    model_name,
                    delivered_response_bytes: state.delivered_completion_chars(),
                })
                .await;
        }

        // A stream that ended without [DONE] still completes successfully:
        // emit the terminal frame only when meaningful tokens were delivered.
        if !state.done_sent() {
            let _ = sink
                .send(bytes::Bytes::clone(&crate::pipeline::SSE_DONE_BYTES))
                .await;
            state.set_done_sent();
        }

        // Persist the tail of the delivered text. A failure here cannot
        // un-deliver bytes; settlement still bills the real usage row, and only
        // a later crash would lose at most this last checkpoint interval.
        if let Err(error) = sink.flush_delivery().await {
            tracing::error!(
                %error,
                "prepaid stream: final delivered-byte checkpoint failed; usage settlement still applies"
            );
        }

        self.record_streaming_success(
            StreamDispatchParams {
                target,
                combo,
                req,
                model,
                target_format,
                resolved_timeouts,
                started,
                attempt,
                race_size,
                trace_id,
                upstream_request: UpstreamRequest::post_json(String::new(), bytes::Bytes::new()),
            },
            &dctx,
            StreamingSuccessArgs {
                state,
                chunk_id: &chunk_id,
                created,
                model_name,
                connect_and_send_ms,
                status_code,
            },
        )
        .await
    }
}
