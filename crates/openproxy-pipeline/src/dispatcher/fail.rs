//! Manejo de fallos HTTP: clasificación de `UpstreamError` → `CoreError`,
//! respuesta a non-2xx, marcado de cuenta inválida y live-limited.
//! Concentra las llamadas a `self.record_and_fail*` (sin trace_id, con
//! trace_id, con partial-params).

use super::UpstreamDispatcher;
use super::types::{DispatchContext, Non2xxResponseArgs};
use crate::{FailureContext, PipelineRequest, PipelineResult, parse_retry_after_ms};
use openproxy_adapters::upstream::UpstreamError;
use openproxy_types::CancelReason;
use openproxy_types::combos::{Combo, ComboTarget};
use openproxy_types::error::CoreError;
use std::sync::Arc;
use tokio::sync::watch;

/// Último valor publicado por el watchdog del cliente, leído sin avanzar
/// la versión.
pub(crate) fn is_client_disconnected(
    rx: &mut watch::Receiver<Option<CancelReason>>,
) -> Option<CancelReason> {
    *rx.borrow_and_update()
}

impl UpstreamDispatcher {
    /// Construye el `trace_id` con sufijo `:retry{N}` cuando `attempt > 1`.
    pub(crate) async fn record_and_fail(
        &self,
        req: PipelineRequest,
        combo: &Combo,
        target: &ComboTarget,
        ctx: FailureContext<'_>,
    ) -> PipelineResult {
        let trace_id = if ctx.attempt > 1 {
            {
                let mut s = String::with_capacity(48);
                use std::fmt::Write;
                let _ = write!(&mut s, "{}:retry{}", req.trace_id, ctx.attempt - 1);
                s
            }
        } else {
            req.trace_id.to_string()
        };
        self.record_and_fail_with_trace_id(req, combo, target, ctx, trace_id)
            .await
    }

    pub(crate) async fn record_and_fail_with_trace_id(
        &self,
        req: PipelineRequest,
        combo: &Combo,
        target: &ComboTarget,
        ctx: FailureContext<'_>,
        trace_id: String,
    ) -> PipelineResult {
        self.tracker
            .record_and_fail_with_trace_id_and_partial(crate::PartialFailureParams {
                req,
                combo,
                target,
                ctx,
                trace_id,
                acc: None,
                chunk_id: None,
                created: 0,
                model_name: "",
                delivered_response_bytes: 0,
            })
            .await
    }

    /// Reenvía los params al `UsageTracker`. `pub(crate)` porque
    /// `streaming_state.rs` lo invoca.
    pub(crate) async fn record_and_fail_with_trace_id_and_partial(
        &self,
        params: crate::PartialFailureParams<'_>,
    ) -> PipelineResult {
        self.tracker
            .record_and_fail_with_trace_id_and_partial(params)
            .await
    }

    pub(super) async fn handle_upstream_error(
        &self,
        err: UpstreamError,
        req: PipelineRequest,
        combo: &Combo,
        target: &ComboTarget,
        dctx: &DispatchContext<'_>,
        (connect_and_send_ms, ttft_ms): (u64, u64),
    ) -> PipelineResult {
        if matches!(err, UpstreamError::Cancel) {
            let reason = req
                .client_disconnected
                .borrow()
                .unwrap_or(CancelReason::ClientDisconnected);
            tracing::warn!(
                combo_id = combo.id.0,
                target_id = target.id.0,
                provider = %target.provider_id,
                elapsed_ms = connect_and_send_ms,
                %reason,
                "request cancelled during upstream send; aborting attempt"
            );
            let core_err = CoreError::Cancelled(reason);
            return self
                .record_and_fail(
                    req,
                    combo,
                    target,
                    dctx.fail_ctx_code(
                        &core_err,
                        Some(connect_and_send_ms),
                        None,
                        core_err.http_status(),
                    ),
                )
                .await;
        }

        // This is the local upload-to-headers clock, never an HTTP response.
        // Keep its phase even without a combo pin (including ZDR). Connection
        // acquisition and upload are part of elapsed time, not the TTFT limit.
        if matches!(
            err,
            UpstreamError::Timeout(openproxy_adapters::upstream::UpstreamPhase::Headers)
        ) {
            tracing::warn!(combo_id = combo.id.0, target_id = target.id.0,
                provider = %target.provider_id, phase = "headers", elapsed_ms = connect_and_send_ms,
                ttft_ms, "local upstream TTFT deadline expired");
            let core_err = CoreError::UpstreamTimeout {
                phase: "ttft".into(),
                ms: ttft_ms,
            };
            return self
                .record_and_fail(
                    req,
                    combo,
                    target,
                    dctx.fail_ctx_code(&core_err, Some(connect_and_send_ms), None, 504),
                )
                .await;
        }
        let (status, body) = match err {
            UpstreamError::Timeout(phase) => {
                let phase_label = phase.as_str();
                let config_hint = phase.config_hint();
                tracing::warn!(
                    combo_id = combo.id.0,
                    target_id = target.id.0,
                    provider = %target.provider_id,
                    phase = %phase,
                    elapsed_ms = connect_and_send_ms,
                    config_hint = config_hint,
                    "upstream phase timed out; aborting attempt"
                );
                (
                    504,
                    format!(
                        "upstream phase `{phase_label}` timed out after {connect_and_send_ms}ms (config: {config_hint})"
                    ),
                )
            }
            UpstreamError::Connection(msg)
            | UpstreamError::Tls(msg)
            | UpstreamError::Http(msg)
            | UpstreamError::Decode(msg)
            | UpstreamError::Invalid(msg) => (502, format!("upstream connection error: {msg}")),
            _ => (502, "unknown upstream error".to_string()),
        };

        let is_proxy_rotated = self
            .check_and_trigger_proxy_rotation(
                &target.provider_id,
                target.account_id,
                req.proxy_override.as_ref().map(|(pid, _)| pid.as_str()),
                super::rotation::ProxyRotationTrigger::ConnectError,
                None,
            )
            .await;

        let redacted_proxy = dctx
            .proxy_url
            .as_deref()
            .map(openproxy_types::redaction::redact_secrets);
        let body = if let Some(ref purl) = redacted_proxy {
            if body.contains(purl) {
                body
            } else {
                format!("{body} (via proxy {purl})")
            }
        } else {
            body
        };

        if is_proxy_rotated {
            let old_proxy = redacted_proxy.as_deref().unwrap_or("direct IP");
            self.broadcast_proxy_rotated_notification(
                target.provider_id.as_ref(),
                old_proxy,
                "connection error",
            )
            .await;
        }

        let core_err = CoreError::upstream_error(
            status,
            target.provider_id.to_string(),
            dctx.model.model_id.as_str().to_string(),
            body,
            is_proxy_rotated,
        );

        self.record_and_fail(
            req,
            combo,
            target,
            dctx.fail_ctx_code(
                &core_err,
                Some(connect_and_send_ms),
                None,
                core_err.http_status(),
            ),
        )
        .await
    }

    /// Publica una notificación `account_invalid` deduplicada por
    /// `account_invalid:{aid}`. Fire-and-forget.
    async fn broadcast_account_invalid_notification(
        &self,
        aid: openproxy_types::ids::AccountId,
        provider_id_str: String,
        model_id_str: String,
        status_code: u16,
    ) {
        let dedup_key = format!("account_invalid:{}", aid.0);
        let payload = serde_json::json!({
            "code": "account_invalid",
            "message": format!(
                "Account {} on {} rejected by upstream (HTTP {})",
                aid.0, provider_id_str, status_code,
            ),
            "provider_id": &provider_id_str,
            "details": {
                "account_id": aid.0,
                "provider_id": &provider_id_str,
                "model_id": &model_id_str,
                "status_code": status_code,
            },
        });
        self.async_repo()
            .run(move |repo| {
                repo.insert_and_broadcast_notification(
                    "system",
                    &payload,
                    Some(&dedup_key),
                    Some(&provider_id_str),
                )
            })
            .await
            .ok();
    }

    /// Publica `proxy_failed` cuando un proxy rota.
    async fn broadcast_proxy_rotated_notification(
        &self,
        provider_id_str: &str,
        bad_proxy: &str,
        trigger_desc: &str,
    ) {
        let bad_proxy = openproxy_types::redaction::redact_secrets(bad_proxy);
        let dedup_key = format!("proxy_failed:{provider_id_str}:{bad_proxy}");
        let payload = serde_json::json!({
            "code": "proxy_failed",
            "message": format!(
                "Proxy {bad_proxy} failed for {provider_id_str} ({trigger_desc}); rotated to next candidate"
            ),
            "provider_id": provider_id_str,
            "details": {
                "proxy_url": bad_proxy,
                "provider_id": provider_id_str,
                "trigger": trigger_desc,
            },
        });
        let pid = provider_id_str.to_string();
        self.async_repo()
            .run(move |repo| {
                repo.insert_and_broadcast_notification(
                    "system",
                    &payload,
                    Some(&dedup_key),
                    Some(&pid),
                )
            })
            .await
            .ok();
    }

    /// Maneja respuestas non-2xx: rotación de proxy (por status o
    /// rate-limit), broadcast de cuenta inválida si 401/403, marcado
    /// `live_limited` si el body trae `RESOURCE_EXHAUSTED`, y
    /// clasificación con `is_hard_skip` para que el circuit breaker no
    /// penalice errores de forma del request.
    pub(super) async fn handle_non_2xx_response(
        &self,
        args: Non2xxResponseArgs<'_>,
        dctx: &DispatchContext<'_>,
    ) -> PipelineResult {
        let Non2xxResponseArgs {
            status_code,
            retry_after_header,
            mut body_str,
            req,
            combo,
            target,
            connect_and_send_ms,
            ttft_ms,
        } = args;
        let retry_after_ms = retry_after_header.and_then(parse_retry_after_ms);
        let is_rate_limited_status = status_code == 429 || status_code == 408 || status_code == 503;
        let retry_ms = retry_after_ms.unwrap_or(300_000);

        let trigger = if is_rate_limited_status {
            super::rotation::ProxyRotationTrigger::RateLimited
        } else {
            super::rotation::ProxyRotationTrigger::Status(status_code)
        };
        let is_proxy_rotated = self
            .check_and_trigger_proxy_rotation(
                &target.provider_id,
                target.account_id,
                req.proxy_override.as_ref().map(|(pid, _)| pid.as_str()),
                trigger,
                is_rate_limited_status.then_some(retry_ms),
            )
            .await;

        if is_proxy_rotated {
            let trigger_desc = if is_rate_limited_status {
                "rate limited"
            } else {
                "upstream status error"
            };
            let old_proxy = dctx
                .proxy_url
                .as_deref()
                .map(openproxy_types::redaction::redact_secrets);
            self.broadcast_proxy_rotated_notification(
                target.provider_id.as_ref(),
                old_proxy.as_deref().unwrap_or("direct IP"),
                trigger_desc,
            )
            .await;
        }

        // Classify the upstream answer once. The same verdict drives both the
        // body rewrite and the error construction below, so the two can never
        // disagree about whether this was a depletion.
        let zai_depletion = if target.provider_id.as_str() == "zai" {
            let mut probe = CoreError::upstream_error(
                status_code,
                "zai",
                dctx.model.model_id.as_str(),
                &body_str,
                false,
            );
            let depleted =
                openproxy_adapters::adapters::zai::is_zcode_entitlement_exhaustion(&probe);
            if req.zdr
                && let CoreError::UpstreamError { ref mut body, .. } = probe
            {
                openproxy_types::zdr::zeroize_string(body);
            }
            depleted
        } else {
            false
        };
        let mut body_str = if target.provider_id.as_str() == "zai" {
            let logged_body = if req.zdr {
                "<redacted:zdr>"
            } else {
                body_str.as_str()
            };
            tracing::warn!(
                status_code,
                account_id = ?target.account_id,
                upstream_body = %logged_body,
                "Z.ai upstream non-2xx raw response"
            );
            if zai_depletion {
                if req.zdr {
                    openproxy_types::zdr::zeroize_string(&mut body_str);
                }
                r#"{"error":{"code":"entitlement_exhausted","message":"Z.ai selected quota is exhausted or expired"}}"#.to_owned()
            } else {
                // Never assert anything about the paid fallback here. The
                // fallback runs before this point for every answer recognised
                // as depletion, so a blanket "was not attempted" is false for
                // exactly the errors a reader needs to understand: the ones
                // that did *not* look like depletion. Name the route that
                // answered and let its body speak.
                let rewritten = format!(
                    "Z.ai upstream rejected the selected route (HTTP {status_code}); upstream: {body_str}"
                );
                if req.zdr {
                    openproxy_types::zdr::zeroize_string(&mut body_str);
                }
                rewritten
            }
        } else if let Some(ref purl) = dctx.proxy_url {
            let redacted = openproxy_types::redaction::redact_secrets(purl);
            if body_str.contains(&redacted) {
                body_str
            } else {
                let rewritten = format!("{body_str} (via proxy {redacted})");
                if req.zdr {
                    openproxy_types::zdr::zeroize_string(&mut body_str);
                }
                rewritten
            }
        } else {
            body_str
        };

        if target.provider_id.as_str() != "zai"
            && (status_code == 401 || status_code == 403)
            && let Some(aid) = target.account_id
        {
            self.broadcast_account_invalid_notification(
                aid,
                target.provider_id.to_string(),
                dctx.model.model_id.as_str().to_string(),
                status_code,
            )
            .await;
        }

        let structured_depletion = zai_depletion;
        let err = if structured_depletion {
            CoreError::upstream_error(
                status_code,
                "zai",
                dctx.model.model_id.as_str(),
                body_str,
                false,
            )
        } else if is_rate_limited_status {
            // RESOURCE_EXHAUSTED marks this (account, model) pair
            // live-limited for 5 minutes. Fire-and-forget: the dispatch
            // path must not block on a SQLite write.
            if status_code == 429
                && body_str.contains("RESOURCE_EXHAUSTED")
                && let Some(aid) = target.account_id
            {
                crate::stages::target_breaker::mark_live_limited_async(
                    Arc::clone(&self.conn),
                    aid,
                    &dctx.model.model_id,
                    "RESOURCE_EXHAUSTED",
                );
            }
            if req.zdr {
                openproxy_types::zdr::zeroize_string(&mut body_str);
            }
            CoreError::RateLimited {
                provider: target.provider_id.to_string(),
                retry_after_ms: retry_ms,
                is_proxy_rotated,
            }
        } else {
            if status_code == 400 && body_str.contains("2013") {
                let logged_body = if req.zdr {
                    "<redacted:zdr>"
                } else {
                    body_str.as_str()
                };
                tracing::warn!(
                    status_code = status_code,
                    provider = %target.provider_id,
                    model = %dctx.model.model_id.as_str(),
                    error_body = %logged_body,
                    openai_request_messages_count = req.openai_request.messages.len(),
                    openai_request_tools_count = req.openai_request.tools.as_ref().map_or(0, std::vec::Vec::len),
                    "MiniMax 2013 error: tool_call/tool_result mismatch."
                );
            }
            // El clasificador marca los errores de forma del request
            // para que el circuit breaker no los penalice.
            let class = crate::error_classification::classify_upstream_error_for_provider(
                Some(target.provider_id.as_str()),
                status_code,
                &body_str,
            );
            let is_hard_skip = class.is_hard_skip();
            if is_hard_skip {
                tracing::debug!(
                    provider = %target.provider_id,
                    model = %dctx.model.model_id.as_str(),
                    status = status_code,
                    class = %class,
                    "non-account error class — will not penalize circuit breaker"
                );
            }
            // River's free hosted offer refuses every call until the account
            // owner accepts data sharing in River's own client; the refusal is
            // structural (hard skip, no rotation, no breaker hit), so say so
            // once at warn so an operator does not read it as an outage. The
            // consent stays with the account owner: OpenProxy never accepts it.
            if target.provider_id.as_str() == "river-pilot"
                && class == crate::error_classification::UpstreamErrorClass::PermissionDenied
                && openproxy_adapters::adapters::river::parse_river_error_code(&body_str).as_deref()
                    == Some("sharing_required")
            {
                tracing::warn!(
                    provider = %target.provider_id,
                    account = target.account_id.map(|a| a.0),
                    model = %dctx.model.model_id.as_str(),
                    "river-pilot: account has not accepted data sharing; accept it in River Pilot (see docs/river-pilot-sharing.md) then retry"
                );
            }
            CoreError::upstream_error_classified(
                status_code,
                target.provider_id.to_string(),
                dctx.model.model_id.as_str().to_string(),
                body_str,
                is_proxy_rotated,
                class,
            )
        };

        self.record_and_fail(
            req,
            combo,
            target,
            dctx.fail_ctx_code(&err, Some(connect_and_send_ms), ttft_ms, status_code),
        )
        .await
    }
}
