//! Streaming dispatch failure, disconnect, non-2xx, and success recording helpers.

use super::UpstreamDispatcher;
use super::types::{
    DispatchContext, Non2xxResponseArgs, StreamDispatchParams, StreamFailureContext,
    StreamingNon2xxArgs, StreamingSuccessArgs,
};
use crate::PipelineResult;
use openproxy_types::combos::{Combo, ComboTarget};
use openproxy_types::error::CoreError;
use std::time::Instant;

impl UpstreamDispatcher {
    pub(super) async fn fail_stream_with_error(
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
            delivered_response_bytes: fctx.delivered_response_bytes,
        })
        .await
    }

    fn extract_inline_upstream_error(
        fctx: &StreamFailureContext<'_>,
        elapsed_ms: Option<u64>,
        reason_label: &str,
    ) -> Option<(CoreError, u16)> {
        let (code, message) = fctx
            .acc
            .as_ref()
            .and_then(|a| a.extract_upstream_error_from_raw())?;
        let logged_message = if fctx.req.zdr {
            "<redacted:zdr>"
        } else {
            message.as_str()
        };
        tracing::warn!(
            combo_id = fctx.combo.id.0,
            target_id = fctx.target.id.0,
            provider = %fctx.target.provider_id,
            model = %fctx.model.model_id.as_str(),
            elapsed_ms = ?elapsed_ms,
            inline_error_code = code,
            inline_error_message = %logged_message,
            "{reason_label} (code={code})",
        );
        let class = crate::error_classification::classify_upstream_error_for_provider(
            Some(fctx.target.provider_id.as_str()),
            code,
            &message,
        );
        let err = CoreError::upstream_error_classified(
            code,
            fctx.target.provider_id.to_string(),
            fctx.model_name,
            message,
            false,
            class,
        );
        Some((err, code))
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
        if let Some((err, code)) = Self::extract_inline_upstream_error(
            &fctx,
            None,
            "client disconnected but upstream had sent inline SSE error; attributing to upstream error",
        ) {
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
        if let Some((err, code)) = Self::extract_inline_upstream_error(
            &fctx,
            Some(elapsed),
            "sink closed after upstream sent inline SSE error",
        ) {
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
    pub(super) async fn check_preflight_stream_disconnect(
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
    pub(super) async fn handle_streaming_non_2xx(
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
        let body_str = match tokio::time::timeout(
            std::time::Duration::from_secs(5),
            args.response.body.collect_all_zdr(args.req.zdr),
        )
        .await
        {
            Ok(Ok(mut b)) => {
                let s = String::from_utf8_lossy(&b).to_string();
                if args.req.zdr {
                    let _ = openproxy_types::zdr::zeroize_bytes_if_unique(&mut b);
                }
                s
            }
            _ => String::new(),
        };
        self.handle_non_2xx_response(
            Non2xxResponseArgs {
                status_code: args.status_code,
                retry_after_header,
                body_str,
                req: args.req,
                combo: args.combo,
                target: args.target,
                connect_and_send_ms: args.connect_and_send_ms,
                ttft_ms: None,
            },
            dctx,
        )
        .await
    }

    /// Un sink `Discard` (race lane perdedora) no dejó respuesta en el
    /// cliente, así que el `final_response` se materializa desde el
    /// accumulator.
    pub(super) async fn record_streaming_success(
        &self,
        params: StreamDispatchParams<'_>,
        dctx: &DispatchContext<'_>,
        mut args: StreamingSuccessArgs<'_>,
    ) -> PipelineResult {
        let done_sent = args.state.done_sent();
        let usage = args.state.usage.take();
        let usage_presence = args.state.usage_presence;
        let light_counter = args.state.light_counter;
        let acc = args.state.acc.take();
        let ttft_ms = args.state.ttft_ms;
        let stop_reason = args.state.stop_reason.take();
        let chunk_gap_telemetry = (args.state.avg_chunk_gap_ms, args.state.max_chunk_gap_ms);
        let total_ms = params.started.elapsed().as_millis() as u64;

        let is_discard = matches!(
            params.req.stream_sink.as_ref(),
            Some(crate::race_sink::StreamSink::Discard)
        );
        let materialize_body = (self.tracker.is_recording() && !params.req.zdr) || is_discard;

        let built_body: Option<serde_json::Value> = if materialize_body {
            acc.as_deref()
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
                })
        } else {
            None
        };

        let need_both_bodies = self.config.pii_config.pii_enabled
            && self.config.pii_config.pii_reversible
            && self.config.pii_config.pii_redact_logs
            && !params.req.zdr;
        let (mut raw_response_body_json, mut response_body_json) = if need_both_bodies {
            let cloned = built_body.clone();
            (built_body, cloned)
        } else {
            (None, built_body)
        };

        if self.config.pii_config.pii_enabled
            && self.config.pii_config.pii_reversible
            && let Some(ref session) = *params.req.pii_session.lock()
            && let Some(val) = response_body_json.as_mut()
        {
            session.restore_json_value(val);
        }

        let mut final_response_guard: Option<crate::zdr_guard::ZdrOpenAIResponseGuard> = if matches!(
            params.req.stream_sink.as_ref(),
            Some(crate::race_sink::StreamSink::Discard)
        ) {
            response_body_json
                .as_ref()
                .and_then(|v| serde::Deserialize::deserialize(v).ok())
                .map(|resp| crate::zdr_guard::ZdrOpenAIResponseGuard::new(resp, params.req.zdr))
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
        if let Some(resp) = final_response_guard.as_mut().and_then(|g| g.as_mut()) {
            for choice in &mut resp.choices {
                if let Some(mut removed) = choice.message.extra.remove("raw_response_body")
                    && params.req.zdr
                {
                    openproxy_types::zdr::zeroize_json_value(&mut removed);
                }
            }
            usage_fill = crate::dispatcher::unary::ensure_usage_populated(
                resp,
                &params.req.openai_request,
                Some(params.model.model_id.as_str()),
                usage_presence,
                prompt_rail,
            );
            recording_usage = resp.usage.clone();
        } else if usage.is_some()
            || usage_presence.any()
            || (response_body_json.is_none() && light_counter.has_content)
        {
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
                    let prompt = if usage_presence.prompt {
                        usage.as_ref().map_or(1, |u| u.prompt_tokens)
                    } else {
                        openproxy_compression::token_estimate::estimate_request_prompt_tokens_for_rail(
                            &params.req.openai_request,
                            Some(params.model.model_id.as_str()),
                            prompt_rail,
                        )
                        .max(1)
                    };
                    let completion = if usage_presence.completion {
                        usage.as_ref().map_or(1, |u| u.completion_tokens)
                    } else {
                        u32::try_from(light_counter.completion_chars.div_ceil(4))
                            .unwrap_or(u32::MAX)
                            .max(1)
                    };
                    recording_usage = Some(openproxy_types::OpenAIUsage {
                        prompt_tokens: prompt,
                        completion_tokens: completion,
                        total_tokens: prompt.saturating_add(completion),
                        prompt_tokens_details: usage
                            .as_ref()
                            .and_then(|u| u.prompt_tokens_details.clone()),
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
        if let Some(resp) = final_response_guard.as_mut().and_then(|g| g.as_mut())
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

        let recorded_response_body = if params.req.zdr {
            if let Some(ref mut v) = response_body_json {
                openproxy_types::zdr::zeroize_json_value(v);
            }
            if let Some(ref mut v) = raw_response_body_json {
                openproxy_types::zdr::zeroize_json_value(v);
            }
            None
        } else if need_both_bodies {
            raw_response_body_json
        } else {
            response_body_json
        };

        if let Some(mid) = args.state.upstream_message_id.as_deref()
            && crate::message_threads::route_key(
                &params.req,
                params.target,
                params.model,
                params.target_format,
            )
            .is_some()
            && let Some(a) = acc
                .as_deref()
                .filter(|a| !a.is_partial() && !a.is_truncated())
            && let Some(reply) = a
                .finish(args.chunk_id, args.created, args.model_name)
                .pointer("/choices/0/message")
                .and_then(|m| serde_json::from_value(m.clone()).ok())
        {
            self.record_claude_message_thread(
                &params.req,
                params.target,
                params.model,
                params.target_format,
                mid,
                &reply,
            );
        }

        let usage_tuple = self
            .record_success_usage(SuccessUsageRecordArgs {
                req: params.req,
                combo: params.combo,
                target: params.target,
                model: params.model,
                dctx,
                connect_and_send_ms: args.connect_and_send_ms,
                ttft_ms,
                chunk_gap_ms: Some(chunk_gap_telemetry),
                total_ms,
                status_code: args.status_code,
                attempt: params.attempt,
                race_size: params.race_size,
                trace_id: params.trace_id,
                usage_fill,
                primary_usage: recording_usage.as_ref(),
                fallback_usage: usage.as_ref(),
                response_body_json: recorded_response_body,
                request_headers: None,
                response_headers: None,
                is_streaming: true,
                stream_complete: done_sent,
                client_response: is_client_response,
                stop_reason: effective_stop_reason,
                delivered_response_bytes: args.state.delivered_completion_chars(),
            })
            .await;

        PipelineResult {
            status_code: args.status_code,
            error: None,
            final_response: final_response_guard
                .and_then(crate::zdr_guard::ZdrOpenAIResponseGuard::take),
            attempts: params.attempt,
            usage_tuple,
        }
    }

    pub(super) async fn record_success_usage(
        &self,
        args: SuccessUsageRecordArgs<'_>,
    ) -> Option<(
        openproxy_types::RequestId,
        u8,
        openproxy_types::ComboTargetId,
    )> {
        let observed = args.usage_fill.observed;
        let prompt_tokens = observed
            .and_then(|o| o.prompt)
            .or_else(|| args.primary_usage.map(|u| u.prompt_tokens))
            .or_else(|| args.fallback_usage.map(|u| u.prompt_tokens));
        let completion_tokens = observed
            .and_then(|o| o.completion)
            .or_else(|| args.primary_usage.map(|u| u.completion_tokens))
            .or_else(|| args.fallback_usage.map(|u| u.completion_tokens));
        let cached_tokens = observed
            .and_then(|o| o.cached)
            .or_else(|| {
                args.primary_usage
                    .and_then(|u| u.prompt_tokens_details.as_ref())
                    .and_then(|d| d.cached_tokens)
            })
            .or_else(|| {
                args.fallback_usage
                    .and_then(|u| u.prompt_tokens_details.as_ref())
                    .and_then(|d| d.cached_tokens)
            });

        let mut builder = crate::usage_tracker::UsageRecordBuilder::new(
            &self.tracker,
            args.req,
            args.combo,
            args.target,
        )
        .proxy_url(args.dctx.proxy_url.clone())
        .proxy_status(args.dctx.proxy_status.clone())
        .model_opt(Some(args.model))
        .err_opt(None)
        .connect_ms_opt(Some(args.connect_and_send_ms))
        .ttft_ms_opt(args.ttft_ms)
        .total_ms(args.total_ms)
        .status_code(args.status_code)
        .attempt(args.attempt)
        .race_size(args.race_size)
        .trace_id(args.trace_id)
        .prompt_tokens_opt(prompt_tokens)
        .completion_tokens_opt(completion_tokens)
        .cached_tokens(cached_tokens)
        .response_body_json(args.response_body_json)
        .redact_logs(self.config.pii_config.pii_redact_logs)
        .request_headers(args.request_headers)
        .response_headers(args.response_headers)
        .is_streaming(args.is_streaming)
        .stream_complete(args.stream_complete)
        .client_response(args.client_response)
        .usage_estimated(args.usage_fill.estimated)
        .stop_reason(args.stop_reason)
        .delivered_response_bytes(args.delivered_response_bytes);

        if let Some((avg_gap, max_gap)) = args.chunk_gap_ms {
            builder = builder.chunk_gap_ms_opt(avg_gap, max_gap);
        }

        match builder.record().await {
            Ok(id) => id,
            Err(e) => {
                tracing::warn!(error = %e, "UsageRecordBuilder failed; non-fatal");
                None
            }
        }
    }
}

pub(super) struct SuccessUsageRecordArgs<'a> {
    pub req: crate::PipelineRequest,
    pub combo: &'a openproxy_types::Combo,
    pub target: &'a openproxy_types::ComboTarget,
    pub model: &'a openproxy_types::Model,
    pub dctx: &'a DispatchContext<'a>,
    pub connect_and_send_ms: u64,
    pub ttft_ms: Option<u64>,
    pub chunk_gap_ms: Option<(Option<u64>, Option<u64>)>,
    pub total_ms: u64,
    pub status_code: u16,
    pub attempt: u8,
    pub race_size: u8,
    pub trace_id: String,
    pub usage_fill: super::translation::UsageFill,
    pub primary_usage: Option<&'a crate::translation::OpenAIUsage>,
    pub fallback_usage: Option<&'a crate::translation::OpenAIUsage>,
    pub response_body_json: Option<serde_json::Value>,
    pub request_headers: Option<std::collections::BTreeMap<String, String>>,
    pub response_headers: Option<std::collections::BTreeMap<String, String>>,
    pub is_streaming: bool,
    pub stream_complete: bool,
    pub client_response: bool,
    pub stop_reason: Option<String>,
    pub delivered_response_bytes: usize,
}
