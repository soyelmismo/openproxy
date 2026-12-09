use super::{StreamContext, StreamingState};
use crate::SSE_DONE_BYTES;
use crate::streaming::ChunkInterceptor;
use openproxy_types::error::CoreError;

pub(crate) struct ChunkProcessor<'a> {
    pub state: &'a mut StreamingState,
    pub dispatcher: &'a crate::dispatcher::UpstreamDispatcher,
}

impl ChunkInterceptor for ChunkProcessor<'_> {
    async fn process_chunk(
        &mut self,
        ctx: &StreamContext<'_>,
        stream: &mut openproxy_adapters::upstream::UpstreamBodyStream,
        event: crate::streaming::ChunkEvent,
    ) -> Result<crate::streaming::ChunkEvent, CoreError> {
        let crate::streaming::ChunkEvent::Data(line_bytes) = event else {
            return Ok(event);
        };
        if self.state.done_sent() {
            return Ok(crate::streaming::ChunkEvent::Done);
        }

        if ctx.target_format == openproxy_types::TargetFormat::Devin {
            // `Box::pin` keeps the Devin frame path's state out of this
            // already-large chain future (debug stack margins are thin).
            return Box::pin(self.process_devin_frame(ctx, stream, &line_bytes)).await;
        }

        if ctx.target.provider_id.as_str() == "kiro" {
            return Box::pin(self.process_kiro_frame(ctx, stream, &line_bytes)).await;
        }

        let Some(line) = decode_and_record_line(self.state, &line_bytes) else {
            return Ok(crate::streaming::ChunkEvent::Skip);
        };

        record_ttft_if_first(ctx, self.state);

        if let Some(cancel_event) = self.check_race_cancelled(ctx).await {
            return Ok(cancel_event);
        }

        if ctx.target_format == openproxy_types::TargetFormat::Openai {
            self.process_openai_format(ctx, stream, line, &line_bytes)
                .await
        } else {
            self.process_translated_format(ctx, stream, line).await
        }
    }
}

pub(super) fn decode_and_record_line<'a>(
    state: &mut StreamingState,
    line_bytes: &'a [u8],
) -> Option<&'a str> {
    let line = std::str::from_utf8(line_bytes)
        .ok()?
        .trim_end_matches(['\r', '\n']);
    if line.is_empty() {
        state.current_event_type = None;
        return None;
    }
    if line.starts_with(':') {
        return None;
    }
    if let Some(a) = state.acc.as_deref_mut() {
        a.append_raw_line(line);
    }
    Some(line)
}

pub(super) fn record_ttft_if_first(ctx: &StreamContext<'_>, state: &mut StreamingState) {
    if state.ttft_ms.is_none() {
        let ttft = ctx.started.elapsed().as_millis() as u64;
        state.ttft_ms = Some(ttft);
        openproxy_types::emit_stage_event!(
            request_id: ctx.req.request_id,
            trace_id: ctx.trace_id,
            stage: "streaming",
            elapsed_ms: ttft,
            api_key_id: ctx.req.api_key_id,
            session_hash: crate::session_affinity::SessionAffinityRegistry::extract_session_hash(ctx.req),
            connect_ms: ctx.connect_and_send_ms,
            ttft_ms: state.ttft_ms,
            status_code: 200,
        );
    }
}

impl ChunkProcessor<'_> {
    pub(super) async fn check_race_cancelled(
        &mut self,
        ctx: &StreamContext<'_>,
    ) -> Option<crate::streaming::ChunkEvent> {
        if ctx
            .req
            .race_cancel
            .as_ref()
            .is_some_and(openproxy_adapters::CancellationToken::is_cancelled)
        {
            let fail_ctx = self.state.make_failure_context(ctx);
            Some(crate::streaming::ChunkEvent::Return(Box::new(
                self.dispatcher
                    .fail_stream_client_disconnected(fail_ctx)
                    .await,
            )))
        } else {
            None
        }
    }

    pub(super) async fn finish_chat_stream(
        &mut self,
        ctx: &StreamContext<'_>,
    ) -> Result<crate::streaming::ChunkEvent, CoreError> {
        if let Some(residual) = self
            .state
            .pii_stage
            .as_deref_mut()
            .and_then(|s| s.finalize())
        {
            let sse_bytes = crate::sse::build_sse_frame(&residual);
            let _ = self.state.send_gated(ctx.sink, sse_bytes).await;
        }
        if !self.state.meaningful_token_sent() {
            self.state.pre_token_buf.clear();
            return Ok(crate::streaming::ChunkEvent::Done);
        }
        if let Err(crate::race_sink::StreamSinkError::Lost) =
            ctx.sink.send(bytes::Bytes::clone(&SSE_DONE_BYTES)).await
        {
            let fail_ctx = self.state.make_failure_context(ctx);
            return Ok(crate::streaming::ChunkEvent::Return(Box::new(
                self.dispatcher
                    .fail_on_sink_send_error(crate::race_sink::StreamSinkError::Lost, fail_ctx)
                    .await,
            )));
        }
        self.state.set_done_sent();
        Ok(crate::streaming::ChunkEvent::Done)
    }

    pub(super) async fn fail_stream_with_partial(
        &mut self,
        ctx: &StreamContext<'_>,
        err: &CoreError,
        status_code: u16,
    ) -> crate::streaming::ChunkEvent {
        let delivered_response_bytes = self.state.delivered_completion_chars();
        let acc_ref = self.state.acc.as_deref_mut().map(|a| {
            a.mark_partial();
            &*a
        });
        crate::streaming::ChunkEvent::Return(Box::new(
            self.dispatcher
                .record_and_fail_with_trace_id_and_partial(crate::PartialFailureParams {
                    req: ctx.req.to_owned(),
                    combo: ctx.combo,
                    target: ctx.target,
                    ctx: crate::FailureContext {
                        proxy_url: ctx.proxy_url.clone(),
                        proxy_status: ctx.proxy_status.clone(),
                        attempt: ctx.attempt,
                        race_size: ctx.race_size,
                        err,
                        started: ctx.started,
                        model: Some(ctx.model),
                        connect_ms: Some(ctx.connect_and_send_ms),
                        ttft_ms: self.state.ttft_ms,
                        status_code,
                    },
                    trace_id: ctx.trace_id.to_string(),
                    acc: acc_ref,
                    chunk_id: Some(ctx.chunk_id),
                    created: ctx.created,
                    model_name: ctx.model_name,
                    delivered_response_bytes,
                })
                .await,
        ))
    }

    pub(super) async fn flush_normalizer_residual(
        &mut self,
        ctx: &StreamContext<'_>,
    ) -> Result<Option<crate::streaming::ChunkEvent>, CoreError> {
        if let Some(residual) = self.state.normalizer.finalize() {
            if let Some(a) = self.state.acc.as_deref_mut() {
                a.append_openai_raw(&residual);
            }
            let deliver_res = self.deliver_payload_through_pii(ctx, &residual).await?;
            if let crate::streaming::ChunkEvent::Return(_) = deliver_res {
                return Ok(Some(deliver_res));
            }
        }
        Ok(None)
    }

    pub(super) async fn handle_done_sentinel(
        &mut self,
        ctx: &StreamContext<'_>,
    ) -> Result<crate::streaming::ChunkEvent, CoreError> {
        if let Some(event) = self.check_race_cancelled(ctx).await {
            return Ok(event);
        }
        if let Some(ret) = self.flush_normalizer_residual(ctx).await? {
            return Ok(ret);
        }
        self.finish_chat_stream(ctx).await
    }

    /// Sincroniza metadatos de chunk (usage y stop_reason) con el StreamingState
    /// y el acumulador si está presente.
    pub(super) fn sync_chunk_metadata_to_accumulator(
        ctx: &StreamContext<'_>,
        state: &mut StreamingState,
        usage: Option<crate::translation::OpenAIUsage>,
        usage_presence: openproxy_types::UsagePresence,
        stop_reason: Option<String>,
        overwrite_stop_reason: bool,
    ) {
        if let Some(new_usage) = usage {
            let (merged, merged_presence) = match state.usage.take() {
                Some(existing) => crate::sse::merge_usage_with_presence(
                    existing,
                    state.usage_presence,
                    new_usage,
                    usage_presence,
                ),
                None => (new_usage, state.usage_presence.merge(usage_presence)),
            };
            state.usage_presence = merged_presence;

            // `state.usage` stays the raw upstream observation for the usage
            // tracker. The prefix discount is a client-wire adjustment only;
            // applying it to the recorded value would understate real cost.
            state.usage = Some(merged.clone());
            let mut client_usage = merged;

            // Discount prefix tokens if a system prefix was dynamically injected
            if let Some(prefix) = ctx.req.active_system_prefix.as_deref() {
                // Same tokenizer as the unary path: the resolved target model
                // id, never the client-facing combo alias.
                let model = Some(ctx.model.model_id.as_str());
                let prefix_tokens =
                    crate::dispatcher::translation::injected_prefix_tokens(prefix, model);

                // Client-only discount. Do not clamp upward with a heuristic:
                // the raw `state.usage` remains the recorded observation.
                crate::dispatcher::translation::discount_client_prefix(
                    &mut client_usage,
                    prefix_tokens,
                );
            }
            // A total the upstream never reported is materialized on the
            // client copy only; presence stays `false` for the record.
            crate::dispatcher::translation::materialize_wire_total(
                &mut client_usage,
                state.usage_presence,
            );

            state.client_usage = Some(client_usage);
        }
        if (overwrite_stop_reason && stop_reason.is_some())
            || (stop_reason.is_some() && state.stop_reason.is_none())
        {
            state.stop_reason = stop_reason;
        }
        if let Some(a) = state.acc.as_deref_mut() {
            if let Some(u) = &state.usage {
                a.set_usage_with_presence(u.to_owned(), state.usage_presence);
            }
            if let Some(sr) = &state.stop_reason {
                a.set_stop_reason(sr);
            }
        }
    }

    fn emit_reasoning_summary_if_needed(&self, ctx: &StreamContext<'_>) {
        if self.state.reasoning_progress.saw_reasoning() {
            self.emit_reasoning_summary(ctx);
        }
    }

    /// Procesa el payload a través de la etapa PII, construye el frame SSE
    /// y lo envía al sink del cliente. Si el envío al sink falla, despacha
    /// el error correspondiente al dispatcher y retorna `ChunkEvent::Return`.
    pub(super) async fn deliver_payload_through_pii(
        &mut self,
        ctx: &StreamContext<'_>,
        payload_str: &str,
    ) -> Result<crate::streaming::ChunkEvent, CoreError> {
        use crate::streaming::{StreamAction, StreamingChunkStage};

        let pii_action = match self.state.pii_stage.as_deref_mut() {
            Some(stage) => stage.process_chunk(payload_str),
            None => StreamAction::Passthrough,
        };
        let final_payload = match &pii_action {
            StreamAction::Mutate(s) => s.as_str(),
            StreamAction::Skip => return Ok(crate::streaming::ChunkEvent::Skip),
            _ => payload_str,
        };

        let sanitized_storage: Option<String>;
        let payload_to_send = if ctx.combo.sanitize_response.unwrap_or(false) {
            let model_override = ctx
                .combo
                .real_model_id
                .as_deref()
                .unwrap_or(&ctx.req.openai_request.model);
            let purge_reasoning = ctx.combo.purge_reasoning.unwrap_or(false);
            sanitized_storage = crate::response_sanitizer::sanitize_streaming_chunk(
                final_payload,
                model_override,
                purge_reasoning,
            );
            match &sanitized_storage {
                Some(s) => s.as_str(),
                None => return Ok(crate::streaming::ChunkEvent::Skip),
            }
        } else {
            final_payload
        };

        let sse_bytes = crate::sse::build_sse_frame(payload_to_send);

        if let Err(e) = self.state.send_gated(ctx.sink, sse_bytes).await {
            self.emit_reasoning_summary_if_needed(ctx);
            let fail_ctx = self.state.make_failure_context(ctx);
            return Ok(crate::streaming::ChunkEvent::Return(Box::new(
                self.dispatcher.fail_on_sink_send_error(e, fail_ctx).await,
            )));
        }

        Ok(crate::streaming::ChunkEvent::Skip)
    }
}
