//! `dispatch_upstream_non_streaming`: the single upstream send for unary
//! responses, including retry preconditions and empty-response handling.
//! Split from `dispatcher/unary.rs` to keep each file under the LOC invariant.

use super::super::types::{
    DispatchContext, DispatchParams, Non2xxResponseArgs, NonStreamingSuccessArgs,
};
use super::super::{Dispatcher, UpstreamDispatcher};
use crate::PipelineResult;
use crate::inline_tools::extract_inline_tools_from_response;
use crate::think_extractor::extract_think_from_response;
use openproxy_adapters::upstream::UpstreamRequest;
use openproxy_types::error::CoreError;
use std::time::Instant;

use super::super::translation::ensure_usage_populated;
use super::super::translation::translate_non_streaming_body_with_presence;
use super::is_empty_response;
use super::sink::emit_unary_response_to_stream_sink;

/// Folded responses (Kiro/Devin/CommandCode SSE) synthesize a complete usage
/// object from upstream events; when it exists, all its fields are observed
/// by construction. This is not a re-read of a reserialized JSON body.
fn synthetic_usage_presence(
    resp: &openproxy_types::OpenAIResponse,
) -> openproxy_types::UsagePresence {
    if resp.usage.is_some() {
        openproxy_types::UsagePresence::all()
    } else {
        openproxy_types::UsagePresence::none()
    }
}

use crate::zdr_guard::{
    ZdrBytesGuard, ZdrCowStrGuard, ZdrJsonGuard, ZdrOpenAIResponseGuard, ZdrStringGuard,
    ZdrUpstreamRequestGuard,
};

impl UpstreamDispatcher {
    pub(crate) async fn dispatch_upstream_non_streaming(
        &self,
        params: DispatchParams<'_>,
        dctx: DispatchContext<'_>,
        upstream_request: UpstreamRequest,
    ) -> PipelineResult {
        let zdr = params.req.zdr;
        let upstream_request = ZdrUpstreamRequestGuard::new(upstream_request, zdr);
        let send_start = Instant::now();
        let reason = *params.req.client_disconnected.borrow();
        if let Some(reason) = reason {
            drop(upstream_request);
            let elapsed = send_start.elapsed().as_millis() as u64;
            tracing::warn!(
                combo_id = params.combo.id.0,
                target_id = params.target.id.0,
                provider = %params.target.provider_id,
                elapsed_ms = elapsed,
                "client disconnected before upstream send; aborting attempt"
            );
            return self
                .record_and_fail(
                    params.req,
                    params.combo,
                    params.target,
                    dctx.fail_ctx_code(
                        &CoreError::Cancelled(reason),
                        Some(elapsed),
                        None,
                        CoreError::Cancelled(reason).http_status(),
                    ),
                )
                .await;
        }

        let cancel_token = super::super::build_request_cancel_token(&params.req);
        let req_body_guard = upstream_request.body_guard();
        let Some(raw_upstream_request) = upstream_request.take() else {
            let err = CoreError::Internal("zdr upstream request guard already consumed".into());
            return self
                .record_and_fail(
                    params.req,
                    params.combo,
                    params.target,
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
                    params.resolved_timeouts.as_resolved(),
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
                    .handle_upstream_error(
                        err,
                        params.req,
                        params.combo,
                        params.target,
                        &dctx,
                        (
                            connect_and_send_ms,
                            params.resolved_timeouts.ttft.as_millis() as u64,
                        ),
                    )
                    .await;
            }
        };

        let status_code = response.status.as_u16();
        let retry_after_header = response
            .headers
            .get("retry-after")
            .or_else(|| response.headers.get("Retry-After"))
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let effective_recording = self.is_recording() && !zdr;
        let response_headers = effective_recording.then(|| {
            // Security (OP-17): upstream responses can carry credentials back
            // (`set-cookie` from the provider, `proxy-authorization`, ...).
            // The recorded row is operator-visible via /admin/api/usage/detail,
            // so it must go through the same redaction as request headers —
            // this is the invariant documented in crate::redact.
            crate::redact::redact_btreemap_sensitive(
                response
                    .headers
                    .iter()
                    .map(|(k, v)| {
                        (
                            k.as_str().to_string(),
                            v.to_str().unwrap_or_default().to_string(),
                        )
                    })
                    .collect::<std::collections::BTreeMap<String, String>>(),
            )
        });

        let ttft_ms = params.started.elapsed().as_millis() as u64;
        if (200..300).contains(&status_code) {
            openproxy_types::emit_stage_event!(
                request_id: params.req.request_id,
                trace_id: params.trace_id,
                stage: "waiting_ttft",
                elapsed_ms: ttft_ms,
                api_key_id: params.req.api_key_id,
            session_hash: crate::session_affinity::SessionAffinityRegistry::extract_session_hash(&params.req),
                connect_ms: connect_and_send_ms,
                status_code: status_code,
            );
        }

        let collected_bytes = match self
            .collect_non_streaming_body(
                response,
                status_code,
                &params,
                &dctx,
                connect_and_send_ms,
                ttft_ms,
            )
            .await
        {
            Ok(b) => b,
            Err(fail_res) => return *fail_res,
        };
        let body_bytes = ZdrBytesGuard::new(collected_bytes, zdr);

        if !(200..300).contains(&status_code) {
            let body_str = ZdrStringGuard::new(
                String::from_utf8_lossy(body_bytes.as_bytes()).into_owned(),
                zdr,
            );
            drop(body_bytes);
            return self
                .handle_non_2xx_response(
                    Non2xxResponseArgs {
                        status_code,
                        retry_after_header: retry_after_header.as_deref(),
                        body_str: body_str.take(),
                        req: params.req,
                        combo: params.combo,
                        target: params.target,
                        connect_and_send_ms,
                        ttft_ms: Some(ttft_ms),
                    },
                    &dctx,
                )
                .await;
        }

        let (response_body_raw, parsed_openai_response, usage_presence) =
            match parse_unary_upstream_body(
                params.target.provider_id.as_str(),
                params.target_format,
                body_bytes.as_bytes(),
                &params.req,
            ) {
                Ok(parsed) => parsed,
                Err(err) => {
                    drop(body_bytes);
                    return self
                        .record_and_fail(
                            params.req,
                            params.combo,
                            params.target,
                            dctx.fail_ctx_code(
                                &err,
                                Some(connect_and_send_ms),
                                Some(ttft_ms),
                                err.http_status(),
                            ),
                        )
                        .await;
                }
            };
        drop(body_bytes);

        let response_body_raw = ZdrJsonGuard::new(response_body_raw, zdr);
        let mut openai_response = ZdrOpenAIResponseGuard::new(parsed_openai_response, zdr);

        if let Some(resp) = openai_response.as_mut() {
            for choice in &mut resp.choices {
                if let Some(mut removed) = choice.message.extra.remove("raw_response_body")
                    && zdr
                {
                    openproxy_types::zdr::zeroize_json_value(&mut removed);
                }
            }

            // The Claude Code adapter renames tool names for the upstream; map them
            // back so the client sees the names it declared.
            if params.target.provider_id.as_str() == "claude-code"
                && let Some(map) = crate::claude_tool_names::build_restore_map(&params.req)
            {
                crate::claude_tool_names::restore_response_tool_names(resp, &map);
            }
        }

        if openai_response.as_ref().is_none_or(is_empty_response) {
            let err = CoreError::UpstreamConnection(
                "upstream returned 200 but response is empty (content=null, finish_reason=null, no tool_calls, no reasoning) — treating as error for retry".to_string(),
            );
            return self
                .record_and_fail(
                    params.req,
                    params.combo,
                    params.target,
                    dctx.fail_ctx_code(&err, Some(connect_and_send_ms), Some(ttft_ms), 502),
                )
                .await;
        }

        let (usage_fill, recorded_usage) = if let Some(resp) = openai_response.as_mut() {
            if self.config.pii_config.pii_enabled
                && self.config.pii_config.pii_reversible
                && let Some(ref session) = *params.req.pii_session.lock()
            {
                session.restore_openai_response(resp);
            }

            // Guarantee robust BPE token estimation if upstream omitted usage.
            // Presence is tracked per field from the raw upstream body so an
            // explicit zero is preserved as observed rather than re-estimated.
            let prompt_rail = openproxy_compression::token_estimate::PromptRail::Translated;
            let usage_fill = ensure_usage_populated(
                resp,
                &params.req.openai_request,
                Some(params.model.model_id.as_str()),
                usage_presence,
                prompt_rail,
            );
            // Snapshot before the client-only prefix discount: the usage tracker
            // must never persist a value read back from the adjusted client wire.
            let recorded_usage = resp.usage.clone();

            // If a system prefix was injected dynamically into this target, discount its tokens
            // from usage.prompt_tokens so the downstream client observes exact, untampered billing.
            if usage_presence.prompt
                && let Some(prefix) = params.req.active_system_prefix.as_deref()
                && let Some(usage) = resp.usage.as_mut()
            {
                let tokens = crate::dispatcher::translation::injected_prefix_tokens(
                    prefix,
                    Some(params.model.model_id.as_str()),
                );
                crate::dispatcher::translation::discount_client_prefix(usage, tokens);
            }

            if params.combo.sanitize_response.unwrap_or(false) {
                let model_override = params
                    .combo
                    .real_model_id
                    .as_deref()
                    .unwrap_or(&params.req.openai_request.model);
                let purge_reasoning = params.combo.purge_reasoning.unwrap_or(false);
                crate::response_sanitizer::sanitize_unary_response(
                    resp,
                    model_override,
                    purge_reasoning,
                );
            }
            (usage_fill, recorded_usage)
        } else {
            (crate::dispatcher::translation::UsageFill::default(), None)
        };

        let recorded_response_body = if effective_recording {
            let raw_val = response_body_raw.take();
            openai_response.as_ref().map(|resp| {
                if self.config.pii_config.pii_enabled && !self.config.pii_config.pii_redact_logs {
                    serde_json::to_value(resp).unwrap_or_else(|_| raw_val.clone())
                } else if !self.config.pii_config.pii_enabled {
                    serde_json::to_value(resp).unwrap_or(raw_val)
                } else {
                    raw_val
                }
            })
        } else {
            drop(response_body_raw);
            None
        };

        let rotation_enabled = params
            .combo
            .timeout_overrides
            .as_deref()
            .is_some_and(|o| o.rotation_budget_ms.is_some());
        let reason = *params.req.client_disconnected.borrow();
        let rotation_timeout = openproxy_types::CancelReason::WatchdogTimeout;
        let sink_failure = if rotation_enabled && reason == Some(rotation_timeout) {
            Some((CoreError::Cancelled(rotation_timeout), 504))
        } else if let Some(sink) = params.req.stream_sink.as_ref()
            && let Some(resp) = openai_response.as_ref()
        {
            match emit_unary_response_to_stream_sink(sink, resp).await {
                Ok(()) => None,
                Err(sink_err) => Some(map_unary_sink_error(
                    sink_err,
                    *params.req.client_disconnected.borrow(),
                )),
            }
        } else {
            None
        };
        if let Some((err, status)) = sink_failure {
            return self
                .record_and_fail(
                    params.req,
                    params.combo,
                    params.target,
                    dctx.fail_ctx_code(&err, Some(connect_and_send_ms), Some(ttft_ms), status),
                )
                .await;
        }

        let Some(final_openai_response) = openai_response.take() else {
            let err = CoreError::Internal("zdr response guard already consumed".into());
            return self
                .record_and_fail(
                    params.req,
                    params.combo,
                    params.target,
                    dctx.fail_ctx_code(&err, Some(connect_and_send_ms), Some(ttft_ms), 500),
                )
                .await;
        };

        self.record_non_streaming_success(
            params,
            &dctx,
            NonStreamingSuccessArgs {
                status_code,
                connect_and_send_ms,
                ttft_ms,
                response_headers,
                response_body_raw: recorded_response_body,
                openai_response: final_openai_response,
                recorded_usage,
                usage_fill,
            },
        )
        .await
    }
}

pub(crate) fn map_unary_sink_error(
    sink_err: crate::StreamSinkError,
    cancel_reason: Option<openproxy_types::CancelReason>,
) -> (CoreError, u16) {
    match sink_err {
        crate::StreamSinkError::RotationDeadline => (
            CoreError::Cancelled(openproxy_types::CancelReason::WatchdogTimeout),
            504,
        ),
        crate::StreamSinkError::Lost => {
            let err = CoreError::RaceLost;
            let status = err.http_status();
            (err, status)
        }
        crate::StreamSinkError::Closed => match cancel_reason {
            Some(r @ openproxy_types::CancelReason::WatchdogTimeout) => {
                (CoreError::Cancelled(r), 504)
            }
            Some(r) => (CoreError::Cancelled(r), 499),
            None => (
                CoreError::Cancelled(openproxy_types::CancelReason::ClientDisconnected),
                499,
            ),
        },
        crate::StreamSinkError::DeliveryNotRecorded => (
            CoreError::Internal("prepaid stream: delivered bytes could not be checkpointed".into()),
            500,
        ),
    }
}

/// Parses and translates a non-streaming upstream body into `(raw_json, openai_response, usage_presence)`.
///
/// Devin and Kiro endpoints emit stream envelopes (Connect-RPC protobuf or AWS EventStream binary),
/// so unary callers fold the whole body into an OpenAI response instead of parsing as JSON.
fn parse_unary_upstream_body(
    provider_id: &str,
    target_format: openproxy_types::TargetFormat,
    body_bytes: &[u8],
    req: &crate::PipelineRequest,
) -> Result<
    (
        serde_json::Value,
        openproxy_types::OpenAIResponse,
        openproxy_types::UsagePresence,
    ),
    CoreError,
> {
    let model = &req.openai_request.model;
    let folded = if provider_id == "kiro" {
        Some(
            openproxy_adapters::adapters::kiro::fold_kiro_body_to_openai_response(
                body_bytes, model,
            )?,
        )
    } else if target_format == openproxy_types::TargetFormat::Devin {
        Some(crate::sse::devin::fold_devin_body_to_openai_response(
            body_bytes, model,
        )?)
    } else {
        None
    };

    if let Some(resp) = folded {
        let presence = synthetic_usage_presence(&resp);
        let raw = if req.zdr {
            serde_json::Value::Null
        } else {
            serde_json::to_value(&resp).unwrap_or_default()
        };
        return Ok((raw, resp, presence));
    }

    match serde_json::from_slice::<serde_json::Value>(body_bytes) {
        Ok(raw) => {
            let raw_guard = ZdrJsonGuard::new(raw, req.zdr);
            let raw_ref = raw_guard.as_ref().unwrap_or(&serde_json::Value::Null);
            let (resp, presence) =
                translate_non_streaming_body_with_presence(target_format, raw_ref, req)?;
            let think_extracted = extract_think_from_response(resp);
            let resp = extract_inline_tools_from_response(think_extracted);
            let out_raw = if req.zdr {
                serde_json::Value::Null
            } else {
                raw_guard.take()
            };
            Ok((out_raw, resp, presence))
        }
        Err(e) => {
            let body_guard = ZdrCowStrGuard::new(String::from_utf8_lossy(body_bytes), req.zdr);
            let body_str = body_guard.as_str();
            if target_format == openproxy_types::TargetFormat::CommandCodeGo
                || body_str.starts_with("data:")
                || body_str.starts_with("event:")
                || body_str.contains("\ndata:")
                || body_str.contains("\nevent:")
                || (body_str.trim_start().starts_with('{') && body_str.contains('\n'))
            {
                let (resp, presence) =
                    crate::sse::parse_sse_stream_to_openai_response_with_presence(
                        target_format,
                        body_str,
                        model,
                    )?;
                let raw = if req.zdr {
                    serde_json::Value::Null
                } else {
                    serde_json::to_value(&resp).unwrap_or_default()
                };
                let think_extracted = extract_think_from_response(resp);
                Ok((
                    raw,
                    extract_inline_tools_from_response(think_extracted),
                    presence,
                ))
            } else {
                Err(CoreError::Parse(format!(
                    "invalid json in upstream response: {e}"
                )))
            }
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/dispatcher__unary__send.rs"]
mod tests;
