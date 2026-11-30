//! `dispatch_upstream_non_streaming`: the single upstream send for unary
//! responses, including retry preconditions and empty-response handling.
//! Split from `dispatcher/unary.rs` to keep each file under the LOC invariant.

use super::super::types::{DispatchContext, DispatchParams, NonStreamingSuccessArgs};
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

impl UpstreamDispatcher {
    pub(crate) async fn dispatch_upstream_non_streaming(
        &self,
        params: DispatchParams<'_>,
        dctx: DispatchContext<'_>,
        upstream_request: UpstreamRequest,
    ) -> PipelineResult {
        let send_start = Instant::now();
        let reason = *params.req.client_disconnected.borrow();
        if let Some(reason) = reason {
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

        let cancel_token = build_unary_cancel_token(&params.req);
        let result = self
            .config
            .upstream_client
            .call(
                upstream_request,
                openproxy_adapters::upstream::TimeoutProfile::Custom(
                    params.resolved_timeouts.as_resolved(),
                ),
                cancel_token,
            )
            .await;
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
                        connect_and_send_ms,
                    )
                    .await;
            }
        };

        let status_code = response.status.as_u16();
        let response_headers = self.is_recording().then(|| {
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

        let body_bytes = match self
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

        if !(200..300).contains(&status_code) {
            let retry_after_header = response_headers
                .as_ref()
                .and_then(|h: &std::collections::BTreeMap<String, String>| {
                    h.get("retry-after").or_else(|| h.get("Retry-After"))
                })
                .map(String::as_str);
            let body_str = String::from_utf8_lossy(&body_bytes).to_string();
            return self
                .handle_non_2xx_response(
                    status_code,
                    retry_after_header,
                    body_str,
                    params.req,
                    params.combo,
                    params.target,
                    params.model,
                    &dctx,
                    connect_and_send_ms,
                    Some(ttft_ms),
                )
                .await;
        }

        // Devin and Kiro endpoints emit stream envelopes (Connect-RPC protobuf
        // or AWS EventStream binary). A unary client folds the whole body into
        // an OpenAI response instead of parsing as JSON.
        let is_kiro = params.target.provider_id.as_str() == "kiro";
        let (response_body_raw, mut openai_response, usage_presence) = if is_kiro {
            match openproxy_adapters::adapters::kiro::fold_kiro_body_to_openai_response(
                &body_bytes,
                &params.req.openai_request.model,
            ) {
                Ok(resp) => {
                    let presence = synthetic_usage_presence(&resp);
                    let raw = serde_json::to_value(&resp).unwrap_or_default();
                    (raw, resp, presence)
                }
                Err(err) => {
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
            }
        } else {
            match params.target_format {
                openproxy_types::TargetFormat::Devin => {
                    match crate::sse::devin::fold_devin_body_to_openai_response(
                        &body_bytes,
                        &params.req.openai_request.model,
                    ) {
                        Ok(resp) => {
                            let presence = synthetic_usage_presence(&resp);
                            let raw = serde_json::to_value(&resp).unwrap_or_default();
                            (raw, resp, presence)
                        }
                        Err(err) => {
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
                    }
                }
                _ => match serde_json::from_slice::<serde_json::Value>(&body_bytes) {
                    Ok(raw) => {
                        let (resp, presence) = match translate_non_streaming_body_with_presence(
                            params.target_format,
                            &raw,
                            &params.req,
                        ) {
                            Ok(r) => r,
                            Err(err) => {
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
                        let think_extracted = extract_think_from_response(resp);
                        let resp = extract_inline_tools_from_response(think_extracted);
                        (raw, resp, presence)
                    }
                    Err(e) => {
                        let body_str = String::from_utf8_lossy(&body_bytes);
                        if params.target_format == openproxy_types::TargetFormat::CommandCodeGo
                            || body_str.starts_with("data:")
                            || body_str.starts_with("event:")
                            || body_str.contains("\ndata:")
                            || body_str.contains("\nevent:")
                            || (body_str.trim_start().starts_with('{') && body_str.contains('\n'))
                        {
                            match crate::sse::parse_sse_stream_to_openai_response_with_presence(
                                params.target_format,
                                &body_str,
                                &params.req.openai_request.model,
                            ) {
                                Ok((resp, presence)) => {
                                    let raw = serde_json::to_value(&resp).unwrap_or_default();
                                    let think_extracted = extract_think_from_response(resp);
                                    (
                                        raw,
                                        extract_inline_tools_from_response(think_extracted),
                                        presence,
                                    )
                                }
                                Err(err) => {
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
                            }
                        } else {
                            let err =
                                CoreError::Parse(format!("invalid json in upstream response: {e}"));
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
                    }
                },
            }
        };

        for choice in &mut openai_response.choices {
            choice.message.extra.remove("raw_response_body");
        }

        // The Claude Code adapter renames tool names for the upstream; map them
        // back so the client sees the names it declared.
        if params.target.provider_id.as_str() == "claude-code"
            && let Some(map) = crate::claude_tool_names::build_restore_map(&params.req)
        {
            crate::claude_tool_names::restore_response_tool_names(&mut openai_response, &map);
        }

        if is_empty_response(&openai_response) {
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

        if self.config.pii_config.pii_enabled
            && self.config.pii_config.pii_reversible
            && let Some(ref session) = *params.req.pii_session.lock()
        {
            session.restore_openai_response(&mut openai_response);
        }

        // Guarantee robust BPE token estimation if upstream omitted usage.
        // Presence is tracked per field from the raw upstream body so an
        // explicit zero is preserved as observed rather than re-estimated.
        // No dispatcher rail proves it forwards the request body byte-for-byte:
        // the OpenAI formatter normalizes messages and tool schemas and then
        // calls the provider adapter, which may rewrite the payload. The pinned
        // Qwen template therefore stays an offline reference and every
        // production rail keeps the clearly-estimated heuristic.
        let prompt_rail = openproxy_compression::token_estimate::PromptRail::Translated;
        let usage_fill = ensure_usage_populated(
            &mut openai_response,
            &params.req.openai_request,
            Some(params.model.model_id.as_str()),
            usage_presence,
            prompt_rail,
        );
        // Snapshot before the client-only prefix discount: the usage tracker
        // must never persist a value read back from the adjusted client wire.
        let recorded_usage = openai_response.usage.clone();

        // If a system prefix was injected dynamically into this target, discount its tokens
        // from usage.prompt_tokens so the downstream client observes exact, untampered billing.
        if usage_presence.prompt
            && let Some(prefix) = params.req.active_system_prefix.as_deref()
            && let Some(usage) = openai_response.usage.as_mut()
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
                &mut openai_response,
                model_override,
                purge_reasoning,
            );
        }

        let recorded_response_body =
            if self.config.pii_config.pii_enabled && !self.config.pii_config.pii_redact_logs {
                serde_json::to_value(&openai_response).unwrap_or_else(|_| response_body_raw.clone())
            } else if !self.config.pii_config.pii_enabled {
                serde_json::to_value(&openai_response).unwrap_or(response_body_raw)
            } else {
                response_body_raw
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
        } else if let Some(sink) = params.req.stream_sink.as_ref() {
            match emit_unary_response_to_stream_sink(sink, &openai_response).await {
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

        self.record_non_streaming_success(
            params,
            &dctx,
            NonStreamingSuccessArgs {
                status_code,
                connect_and_send_ms,
                ttft_ms,
                response_headers,
                response_body_raw: recorded_response_body,
                openai_response,
                recorded_usage,
                usage_fill,
            },
        )
        .await
    }
}

pub(crate) fn build_unary_cancel_token(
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn unary_cancel_token_propagates_race_cancel() {
        let (mut req, _tx) = crate::test_utils::make_request(openproxy_types::ids::ComboId(1));
        let race_token = openproxy_adapters::upstream::CancellationToken::new();
        req.race_cancel = Some(race_token.clone());

        let token = build_unary_cancel_token(&req);
        assert!(!token.is_cancelled());
        race_token.cancel();
        tokio::time::timeout(std::time::Duration::from_millis(200), token.cancelled())
            .await
            .expect("race_cancel must cancel unary upstream token");
        assert!(token.is_cancelled());
    }

    #[test]
    fn map_unary_sink_error_classifies_lost_closed_and_delivery_failures() {
        let (err, status) = map_unary_sink_error(crate::StreamSinkError::Lost, None);
        assert!(matches!(err, CoreError::RaceLost));
        assert_eq!(status, CoreError::RaceLost.http_status());

        let (err, status) = map_unary_sink_error(crate::StreamSinkError::Closed, None);
        assert!(matches!(
            err,
            CoreError::Cancelled(openproxy_types::CancelReason::ClientDisconnected)
        ));
        assert_eq!(status, 499);

        let (err, status) = map_unary_sink_error(crate::StreamSinkError::DeliveryNotRecorded, None);
        assert!(matches!(err, CoreError::Internal(_)));
        assert_eq!(status, 500);
    }
}
