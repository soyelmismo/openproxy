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
use openproxy_adapters::upstream::{CancellationToken, UpstreamRequest};
use openproxy_types::combos::{Combo, ComboTarget};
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
        let dctx = DispatchContext {
            attempt,
            race_size,
            started,
            model,
            proxy_url: upstream_request.proxy.clone(),
            proxy_status: upstream_request.proxy_status.clone(),
        };

        let Some(sink) = req.stream_sink.as_ref() else {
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
            return fail_res;
        }

        let cancel_token = if let Some(rc) = req.race_cancel.as_ref() {
            CancellationToken::from_watch_and_token(
                tokio::sync::watch::Receiver::clone(&req.client_disconnected),
                rc,
            )
        } else {
            CancellationToken::from_watch(tokio::sync::watch::Receiver::clone(
                &req.client_disconnected,
            ))
        };
        let req_proxy_url = upstream_request.proxy.clone();
        let req_proxy_status = upstream_request.proxy_status.clone();
        let request_body_len = upstream_request.body.as_ref().map_or(0, bytes::Bytes::len);
        let result = self
            .config
            .upstream_client
            .call(
                upstream_request,
                openproxy_adapters::upstream::TimeoutProfile::Custom(
                    resolved_timeouts.as_resolved(),
                ),
                cancel_token,
            )
            .await;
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
                        model,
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
        let mut state = StreamingState::new(true);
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
                        req.clone(),
                        combo,
                        target,
                        dctx.fail_ctx_code(
                            &error,
                            Some(connect_and_send_ms),
                            None,
                            error.http_status(),
                        ),
                        trace_id.clone(),
                    )
                    .await;
            }
        };
        if let Some(guard) = guard {
            sink.attach_delivery_guard(guard);
        }

        match state.run_stream_loop(&ctx, self, &mut stream).await {
            Ok(crate::streaming_state::ChunkResult::Return(r)) => return *r,
            Ok(crate::streaming_state::ChunkResult::Break) => {}
            Err(e) => {
                let status_code = e.http_status();
                return self
                    .record_and_fail_with_trace_id(
                        req.clone(),
                        combo,
                        target,
                        dctx.fail_ctx_code(
                            &e,
                            Some(connect_and_send_ms),
                            state.ttft_ms,
                            status_code,
                        ),
                        trace_id.clone(),
                    )
                    .await;
            }
        }

        let client_disconnected = if state.done_sent {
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
            return self
                .fail_stream_client_disconnected(StreamFailureContext {
                    proxy_url: req_proxy_url.clone(),
                    proxy_status: req_proxy_status.clone(),
                    req: req.clone(),
                    combo,
                    target,
                    attempt,
                    race_size,
                    started,
                    model,
                    connect_ms: connect_and_send_ms,
                    ttft_ms: state.ttft_ms,
                    trace_id: trace_id.clone(),
                    acc: state.acc.as_mut(),
                    chunk_id: &chunk_id,
                    created,
                    model_name,
                })
                .await;
        }

        let is_empty_stream = state
            .acc
            .as_ref()
            .is_some_and(crate::sse_accumulator::ResponseAccumulator::is_empty)
            && state.stop_reason.is_none();
        if is_empty_stream {
            let err = CoreError::UpstreamConnection(
                "streaming response was empty (no content, no reasoning, no tool_calls) — treating as error for retry".to_string(),
            );
            let mut acc = state.acc;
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
                })
                .await;
        }

        // A stream that ended without [DONE] still completes successfully:
        // flush the normalizer and PII buffers, then send the terminal frame.
        if !state.done_sent {
            if let Some(residual_json) = state.normalizer.finalize() {
                let sse_bytes = crate::sse::build_sse_frame(&residual_json);
                let _ = sink.send(sse_bytes).await;
            }
            if let Some(residual_json) = state.pii_stage.as_mut().and_then(|s| s.finalize()) {
                let sse_bytes = crate::sse::build_sse_frame(&residual_json);
                let _ = sink.send(sse_bytes).await;
            }
            let _ = sink
                .send(bytes::Bytes::clone(&crate::pipeline::SSE_DONE_BYTES))
                .await;
            state.done_sent = true;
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

    async fn fail_stream_with_error(
        &self,
        err: CoreError,
        mut fctx: StreamFailureContext<'_>,
        status_override: Option<u16>,
    ) -> PipelineResult {
        let dctx = DispatchContext {
            attempt: fctx.attempt,
            race_size: fctx.race_size,
            started: fctx.started,
            model: fctx.model,
            proxy_url: fctx.proxy_url,
            proxy_status: fctx.proxy_status,
        };
        if let Some(a) = fctx.acc.as_deref_mut() {
            a.mark_partial();
        }
        let status = status_override.unwrap_or_else(|| err.http_status());
        let fail_ctx = dctx.fail_ctx_code(&err, Some(fctx.connect_ms), None, status);
        self.record_and_fail_with_trace_id_and_partial(crate::PartialFailureParams {
            req: fctx.req,
            combo: fctx.combo,
            target: fctx.target,
            ctx: fail_ctx,
            trace_id: fctx.trace_id,
            acc: fctx.acc.as_deref(),
            chunk_id: Some(fctx.chunk_id),
            created: fctx.created,
            model_name: fctx.model_name,
        })
        .await
    }

    /// Un error inline del upstream (chunk SSE con code+msg) emitido antes
    /// de la desconexión se atribuye al upstream. Sin él, es cancel del cliente
    /// (status 499) conservando la acumulación parcial para usage/cost tracking,
    /// sin penalizar la salud del upstream con un 502/UpstreamConnection espurio.
    pub(crate) async fn fail_stream_client_disconnected(
        &self,
        fctx: StreamFailureContext<'_>,
    ) -> PipelineResult {
        // El watchdog de rotación canceló el intento antes de emitir nada: el
        // cliente sigue conectado, así que se responde 504 WatchdogTimeout y no
        // se culpa al upstream ni se penaliza su salud.
        if *fctx.req.client_disconnected.borrow()
            == Some(openproxy_types::CancelReason::WatchdogTimeout)
        {
            let err = CoreError::Cancelled(openproxy_types::CancelReason::WatchdogTimeout);
            return self.fail_stream_with_error(err, fctx, Some(504)).await;
        }
        let inline_err = fctx
            .acc
            .as_ref()
            .and_then(|a| a.extract_upstream_error_from_raw());
        if let Some((code, message)) = inline_err {
            tracing::warn!(
                combo_id = fctx.combo.id.0,
                target_id = fctx.target.id.0,
                provider = %fctx.target.provider_id,
                model = %fctx.model.model_id.as_str(),
                inline_error_code = code,
                inline_error_message = %message,
                "client disconnected but upstream had sent inline SSE error (code={code}); attributing to upstream error",
            );
            let class = crate::error_classification::classify_upstream_error(code, &message);
            let err = CoreError::upstream_error_classified(
                code,
                fctx.target.provider_id.to_string(),
                fctx.model_name,
                message,
                false,
                class,
            );
            return self.fail_stream_with_error(err, fctx, Some(code)).await;
        }

        let err = CoreError::Cancelled(openproxy_types::CancelReason::ClientDisconnected);
        self.fail_stream_with_error(err, fctx, Some(499)).await
    }

    /// `Lost` significa que otra race lane ganó. `Closed` significa que
    /// el sink del cliente se cerró. Si el upstream ya había emitido un error inline,
    /// se prioriza ese error. Si el watchdog reportó timeout, se preserva WatchdogTimeout.
    /// De lo contrario, se clasifica como desconexión del cliente (status 499,
    /// CoreError::Cancelled(ClientDisconnected)), sin culpar al upstream ni penalizar salud.
    pub(crate) async fn fail_on_sink_send_error(
        &self,
        e: crate::race_sink::StreamSinkError,
        fctx: StreamFailureContext<'_>,
    ) -> PipelineResult {
        if matches!(e, crate::race_sink::StreamSinkError::RotationDeadline) {
            return self
                .fail_stream_with_error(
                    CoreError::Cancelled(openproxy_types::CancelReason::WatchdogTimeout),
                    fctx,
                    Some(504),
                )
                .await;
        }
        if matches!(e, crate::race_sink::StreamSinkError::Lost) {
            tracing::debug!(
                combo_id = fctx.combo.id.0,
                target_id = fctx.target.id.0,
                "sink send failed: Lost (another race lane won)"
            );
            return self
                .fail_stream_with_error(CoreError::RaceLost, fctx, None)
                .await;
        }

        if matches!(e, crate::race_sink::StreamSinkError::DeliveryNotRecorded) {
            // The first delivered frame could not be checkpointed, so no durable
            // prepaid evidence exists. This is not a client disconnect and not
            // an upstream health signal: fail closed before billing anything.
            let err = CoreError::Internal(
                "prepaid stream: delivered bytes could not be checkpointed before the first frame"
                    .into(),
            );
            return self.fail_stream_with_error(err, fctx, Some(500)).await;
        }

        let elapsed = fctx.started.elapsed().as_millis() as u64;
        let inline_err = fctx
            .acc
            .as_ref()
            .and_then(|a| a.extract_upstream_error_from_raw());
        if let Some((code, message)) = inline_err {
            tracing::warn!(
                combo_id = fctx.combo.id.0,
                target_id = fctx.target.id.0,
                provider = %fctx.target.provider_id,
                model = %fctx.model.model_id.as_str(),
                elapsed_ms = elapsed,
                inline_error_code = code,
                inline_error_message = %message,
                "sink closed after upstream sent inline SSE error (code={code}, elapsed={elapsed}ms)",
            );
            let class = crate::error_classification::classify_upstream_error(code, &message);
            let err = CoreError::upstream_error_classified(
                code,
                fctx.target.provider_id.to_string(),
                fctx.model_name,
                message,
                false,
                class,
            );
            return self.fail_stream_with_error(err, fctx, Some(code)).await;
        }

        let client_disconnected = *fctx.req.client_disconnected.borrow();
        tracing::warn!(
            combo_id = fctx.combo.id.0,
            target_id = fctx.target.id.0,
            provider = %fctx.target.provider_id,
            model = %fctx.model.model_id.as_str(),
            elapsed_ms = elapsed,
            connect_ms = fctx.connect_ms,
            ttft_ms = ?fctx.ttft_ms,
            watchdog_reason = ?client_disconnected,
            "sink send failed: Closed — client disconnected"
        );

        let (err, status) = match client_disconnected {
            Some(reason @ openproxy_types::CancelReason::WatchdogTimeout) => {
                (CoreError::Cancelled(reason), 504)
            }
            Some(reason) => (CoreError::Cancelled(reason), 499),
            None => (
                CoreError::Cancelled(openproxy_types::CancelReason::ClientDisconnected),
                499,
            ),
        };
        self.fail_stream_with_error(err, fctx, Some(status)).await
    }

    /// Corta antes de enviar si el cliente ya se desconectó.
    async fn check_preflight_stream_disconnect(
        &self,
        req: &crate::PipelineRequest,
        combo: &Combo,
        target: &ComboTarget,
        dctx: &DispatchContext<'_>,
        send_start: Instant,
    ) -> Option<PipelineResult> {
        let client_disconnected = *req.client_disconnected.borrow();
        if let Some(reason) = client_disconnected {
            let elapsed = send_start.elapsed().as_millis() as u64;
            tracing::warn!(
                combo_id = combo.id.0,
                target_id = target.id.0,
                provider = %target.provider_id,
                elapsed_ms = elapsed,
                "client disconnected before upstream streaming send; aborting attempt"
            );
            return Some(
                self.record_and_fail(
                    req.clone(),
                    combo,
                    target,
                    dctx.fail_ctx_code(
                        &CoreError::Cancelled(reason),
                        Some(elapsed),
                        None,
                        CoreError::Cancelled(reason).http_status(),
                    ),
                )
                .await,
            );
        }
        None
    }

    /// Extrae `retry-after`, lee el body con timeout de 5s y delega en
    /// `handle_non_2xx_response`.
    async fn handle_streaming_non_2xx(
        &self,
        args: StreamingNon2xxArgs<'_>,
        dctx: &DispatchContext<'_>,
    ) -> PipelineResult {
        let retry_after_header = args
            .response
            .headers
            .get("retry-after")
            .or_else(|| args.response.headers.get("Retry-After"))
            .and_then(|v| v.to_str().ok());
        let margin_outcome = args.response.headers.get("x-margin-outcome").and_then(|v| v.to_str().ok());
        let body_str = match tokio::time::timeout(
            std::time::Duration::from_secs(5),
            args.response.body.collect_all(),
        )
        .await
        {
            Ok(Ok(b)) => String::from_utf8_lossy(&b).to_string(),
            _ => String::new(),
        };
        self.handle_non_2xx_response(
            args.status_code,
            retry_after_header,
            margin_outcome,
            body_str,
            args.req,
            args.combo,
            args.target,
            args.model,
            dctx,
            args.connect_and_send_ms,
            None,
        )
        .await
    }

    /// Un sink `Discard` (race lane perdedora) no dejó respuesta en el
    /// cliente, así que el `final_response` se materializa desde el
    /// accumulator.
    async fn record_streaming_success(
        &self,
        params: StreamDispatchParams<'_>,
        dctx: &DispatchContext<'_>,
        args: StreamingSuccessArgs<'_>,
    ) -> PipelineResult {
        let usage = args.state.usage;
        let usage_presence = args.state.usage_presence;
        let acc = args.state.acc;
        let ttft_ms = args.state.ttft_ms;
        let stop_reason = args.state.stop_reason;
        let done_sent = args.state.done_sent;
        let chunk_gap_telemetry = (args.state.max_chunk_gap_ms, args.state.avg_chunk_gap_ms);
        let total_ms = params.started.elapsed().as_millis() as u64;

        let raw_response_body_json: Option<serde_json::Value> = acc
            .as_ref()
            .map(|a| a.finish(args.chunk_id, args.created, args.model_name))
            .map(|val| {
                // Normalize the recorded body exactly like the unary path does:
                // `<think>` blocks move to `reasoning_content`, and inline tool
                // markup becomes structured `tool_calls`. Without this the
                // recording shows the raw upstream text (DSML blocks, think
                // tags) while the client received clean tool_calls, which makes
                // the two views disagree.
                let think_extracted =
                    crate::think_extractor::extract_think_from_response_value(val);
                crate::inline_tools::extract_inline_tools_from_response_value(think_extracted)
            });

        let mut response_body_json = raw_response_body_json.clone();

        if self.config.pii_config.pii_enabled
            && self.config.pii_config.pii_reversible
            && let Some(ref session) = *params.req.pii_session.lock()
            && let Some(val) = response_body_json.as_mut()
        {
            session.restore_json_value(val);
        }

        let mut final_response: Option<openproxy_types::OpenAIResponse> = if matches!(
            params.req.stream_sink.as_ref(),
            Some(crate::race_sink::StreamSink::Discard)
        ) {
            response_body_json
                .as_ref()
                .and_then(|v| serde::Deserialize::deserialize(v).ok())
        } else {
            None
        };

        let mut usage_fill = crate::dispatcher::translation::UsageFill::default();
        // See the unary path: `TargetFormat::Openai` only names the upstream
        // dialect, not an identity payload (the formatter normalizes messages
        // and tools and the adapter may rewrite them), so no rail qualifies
        // for the pinned template.
        let prompt_rail = openproxy_compression::token_estimate::PromptRail::Translated;
        let mut recording_usage = usage.clone();
        if let Some(resp) = final_response.as_mut() {
            for choice in &mut resp.choices {
                choice.message.extra.remove("raw_response_body");
            }
            usage_fill = crate::dispatcher::unary::ensure_usage_populated(
                resp,
                &params.req.openai_request,
                Some(params.model.model_id.as_str()),
                usage_presence,
                prompt_rail,
            );
            recording_usage = resp.usage.clone();
        } else if usage.is_some() || usage_presence.any() {
            // Non-discard streams have no materialized `final_response`. When
            // every billed field arrived upstream there is nothing to
            // estimate, so no throwaway `OpenAIResponse` is materialized: the
            // observed fold is already the recording usage.
            usage_fill = crate::dispatcher::translation::UsageFill {
                estimated: (!usage_presence.prompt, !usage_presence.completion),
                observed: usage
                    .as_ref()
                    .map(|u| crate::dispatcher::translation::ObservedUsage {
                        prompt: usage_presence.prompt.then_some(u.prompt_tokens),
                        completion: usage_presence.completion.then_some(u.completion_tokens),
                        total: usage_presence.total.then_some(u.total_tokens),
                        cached: usage_presence
                            .cached
                            .then(|| {
                                u.prompt_tokens_details
                                    .as_ref()
                                    .and_then(|d| d.cached_tokens)
                            })
                            .flatten(),
                    }),
            };
            if !usage_presence.prompt || !usage_presence.completion {
                // Only now materialize the accumulated body to estimate the
                // fields upstream omitted. Presence still comes from the
                // parser, never from this reserialized body.
                if let Some(mut resp) = response_body_json
                    .as_ref()
                    .and_then(|v| serde::Deserialize::deserialize(v).ok())
                {
                    let fill = crate::dispatcher::unary::ensure_usage_populated(
                        &mut resp,
                        &params.req.openai_request,
                        Some(params.model.model_id.as_str()),
                        usage_presence,
                        prompt_rail,
                    );
                    usage_fill.estimated = fill.estimated;
                    recording_usage = resp.usage.clone();
                } else {
                    let prompt =
                        openproxy_compression::token_estimate::estimate_request_prompt_tokens_for_rail(
                            &params.req.openai_request,
                            Some(params.model.model_id.as_str()),
                            prompt_rail,
                        )
                        .max(1);
                    let completion = 1;
                    recording_usage = Some(openproxy_types::OpenAIUsage {
                        prompt_tokens: prompt,
                        completion_tokens: completion,
                        total_tokens: prompt.saturating_add(completion),
                        prompt_tokens_details: None,
                    });
                }
            } else {
                recording_usage = usage.clone();
            }
        }

        // Client-wire-only adjustment, applied after `recording_usage` and
        // `usage_fill` captured the raw observation. `stream=false` uses a
        // `Discard` sink, so this `final_response` is what the client gets;
        // without the discount it would bill the injected system prefix.
        // When upstream never reported the prompt, the value here is an
        // estimate over the original request (which did not include the
        // prefix): subtracting would invent a discount that was never billed.
        if let Some(resp) = final_response.as_mut()
            && usage_presence.prompt
            && let Some(prefix) = params.req.active_system_prefix.as_deref()
            && let Some(usage) = resp.usage.as_mut()
        {
            let prefix_tokens = crate::dispatcher::translation::injected_prefix_tokens(
                prefix,
                Some(params.model.model_id.as_str()),
            );
            crate::dispatcher::translation::discount_client_prefix(usage, prefix_tokens);
        }

        let observed = usage_fill.observed;
        let prompt_tokens = observed
            .and_then(|o| o.prompt)
            .or_else(|| recording_usage.as_ref().map(|u| u.prompt_tokens))
            .or_else(|| usage.as_ref().map(|u| u.prompt_tokens));
        let completion_tokens = observed
            .and_then(|o| o.completion)
            .or_else(|| recording_usage.as_ref().map(|u| u.completion_tokens))
            .or_else(|| usage.as_ref().map(|u| u.completion_tokens));
        let cached_tokens = observed
            .and_then(|o| o.cached)
            .or_else(|| {
                recording_usage
                    .as_ref()
                    .and_then(|u| u.prompt_tokens_details.as_ref())
                    .and_then(|d| d.cached_tokens)
            })
            .or_else(|| {
                usage
                    .as_ref()
                    .and_then(|u| u.prompt_tokens_details.as_ref())
                    .and_then(|d| d.cached_tokens)
            });

        let is_client_response = !matches!(
            params.req.stream_sink.as_ref(),
            Some(crate::race_sink::StreamSink::Discard)
        ) && !params.req.race_cancelled;

        let derived_stop_reason = response_body_json
            .as_ref()
            .and_then(|v| v.get("choices"))
            .and_then(|c| c.as_array())
            .and_then(|arr| arr.first())
            .and_then(|choice| choice.get("finish_reason"))
            .and_then(|fr| fr.as_str())
            .map(|s| s.to_string());

        let effective_stop_reason = match stop_reason.as_deref() {
            Some(sr) if !sr.is_empty() => stop_reason,
            _ => derived_stop_reason,
        };

        let recorded_response_body =
            if self.config.pii_config.pii_enabled && self.config.pii_config.pii_redact_logs {
                raw_response_body_json
            } else {
                response_body_json
            };

        if let Some(registry) = self.message_threads.as_ref()
            && params.target.provider_id.as_str() == "claude-code"
            && params.req.active_system_prefix.is_none()
        {
            let canonical = crate::stages::target_headers::session::resolve_canonical_session(
                &params.req.request_headers,
                &params.req.openai_request,
            );
            let message_id_to_record = args
                .state
                .upstream_message_id
                .as_deref()
                .unwrap_or(args.chunk_id);
            registry.record_success(
                &canonical,
                Some(params.target.id),
                &params.req.openai_request.messages,
                message_id_to_record,
            );
        }

        let usage_tuple = match crate::usage_tracker::UsageRecordBuilder::new(
            &self.tracker,
            params.req,
            params.combo,
            params.target,
        )
        .proxy_url(dctx.proxy_url.clone())
        .proxy_status(dctx.proxy_status.clone())
        .model_opt(Some(params.model))
        .err_opt(None)
        .connect_ms_opt(Some(args.connect_and_send_ms))
        .ttft_ms_opt(ttft_ms)
        .chunk_gap_ms_opt(chunk_gap_telemetry.0, chunk_gap_telemetry.1)
        .total_ms(total_ms)
        .status_code(args.status_code)
        .attempt(params.attempt)
        .race_size(params.race_size)
        .trace_id(params.trace_id)
        .prompt_tokens_opt(prompt_tokens)
        .completion_tokens_opt(completion_tokens)
        .cached_tokens(cached_tokens)
        .response_body_json(recorded_response_body)
        .redact_logs(self.config.pii_config.pii_redact_logs)
        .request_headers(None)
        .response_headers(None)
        .is_streaming(true)
        .stream_complete(done_sent)
        .client_response(is_client_response)
        .usage_estimated(usage_fill.estimated)
        .stop_reason(effective_stop_reason)
        .record()
        .await
        {
            Ok(id) => id,
            Err(e) => {
                tracing::warn!(error = %e, "UsageRecordBuilder failed; non-fatal");
                None
            }
        };

        PipelineResult {
            status_code: args.status_code,
            error: None,
            final_response,
            attempts: params.attempt,
            usage_tuple,
        }
    }
}
