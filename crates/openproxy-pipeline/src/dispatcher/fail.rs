//! Manejo de fallos HTTP: clasificación de `UpstreamError` → `CoreError`,
//! respuesta a non-2xx, marcado de cuenta inválida y live-limited.
//! Concentra las llamadas a `self.record_and_fail*` (sin trace_id, con
//! trace_id, con partial-params).

use super::UpstreamDispatcher;
use super::types::DispatchContext;
use crate::{FailureContext, PipelineRequest, PipelineResult, parse_retry_after_ms};
use openproxy_adapters::upstream::UpstreamError;
use openproxy_types::CancelReason;
use openproxy_types::Model;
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
        connect_and_send_ms: u64,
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

        // Con un TTFT explícito, conserva la fase para que el executor rote
        // en vez de tratar el deadline elegido por el operador como un 504 remoto.
        if matches!(
            err,
            UpstreamError::Timeout(openproxy_adapters::upstream::UpstreamPhase::Headers)
        ) && combo
            .timeout_overrides
            .as_deref()
            .is_some_and(|o| o.ttft_ms.is_some())
        {
            let core_err = CoreError::UpstreamTimeout {
                phase: "ttft".into(),
                ms: connect_and_send_ms,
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

        let body = if let Some(ref purl) = dctx.proxy_url {
            if body.contains(purl) {
                body
            } else {
                format!("{body} (via proxy {purl})")
            }
        } else {
            body
        };

        if is_proxy_rotated {
            let old_proxy = dctx.proxy_url.as_deref().unwrap_or("direct IP");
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
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn handle_non_2xx_response(
        &self,
        status_code: u16,
        retry_after_header: Option<&str>,
        margin_outcome: Option<&str>,
        body_str: String,
        req: PipelineRequest,
        combo: &Combo,
        target: &ComboTarget,
        _model: &Model,
        dctx: &DispatchContext<'_>,
        connect_and_send_ms: u64,
        ttft_ms: Option<u64>,
    ) -> PipelineResult {
        if is_margin_no_healthy_sellers(
            target.provider_id.as_str(),
            status_code,
            margin_outcome,
            &body_str,
        ) {
            let err = CoreError::upstream_error_classified(
                status_code,
                target.provider_id.to_string(),
                dctx.model.model_id.as_str().to_string(),
                "The model is temporarily unavailable. Retry the request.".to_owned(),
                false,
                openproxy_types::UpstreamErrorClass::MarginNoHealthySellers,
            );
            return self
                .record_and_fail(
                    req,
                    combo,
                    target,
                    dctx.fail_ctx_code(&err, Some(connect_and_send_ms), ttft_ms, status_code),
                )
                .await;
        }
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
            let old_proxy = dctx.proxy_url.as_deref().unwrap_or("direct IP");
            self.broadcast_proxy_rotated_notification(
                target.provider_id.as_ref(),
                old_proxy,
                trigger_desc,
            )
            .await;
        }

        // Classify the upstream answer once. The same verdict drives both the
        // body rewrite and the error construction below, so the two can never
        // disagree about whether this was a depletion.
        let zai_depletion = target.provider_id.as_str() == "zai"
            && openproxy_adapters::adapters::zai::is_zcode_entitlement_exhaustion(
                &CoreError::upstream_error(
                    status_code,
                    "zai",
                    dctx.model.model_id.as_str(),
                    &body_str,
                    false,
                ),
            );
        let body_str = if target.provider_id.as_str() == "zai" {
            tracing::warn!(
                status_code,
                account_id = ?target.account_id,
                upstream_body = %body_str,
                "Z.ai upstream non-2xx raw response"
            );
            if zai_depletion {
                r#"{"error":{"code":"entitlement_exhausted","message":"Z.ai selected quota is exhausted or expired"}}"#.to_owned()
            } else {
                // Never assert anything about the paid fallback here. The
                // fallback runs before this point for every answer recognised
                // as depletion, so a blanket "was not attempted" is false for
                // exactly the errors a reader needs to understand: the ones
                // that did *not* look like depletion. Name the route that
                // answered and let its body speak.
                format!(
                    "Z.ai upstream rejected the selected route (HTTP {status_code}); upstream: {body_str}"
                )
            }
        } else if let Some(ref purl) = dctx.proxy_url {
            if body_str.contains(purl) {
                body_str
            } else {
                format!("{body_str} (via proxy {purl})")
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
                let model_id = dctx.model.model_id.clone();
                let conn_clone = Arc::clone(&self.conn);
                let handle = tokio::task::spawn_blocking(move || {
                    let conn = conn_clone.lock();
                    let until = (chrono::Utc::now() + chrono::Duration::minutes(5)).to_rfc3339();
                    if let Err(e) = openproxy_db::live_limited::mark_limited(
                        &conn,
                        aid,
                        &model_id,
                        &until,
                        "RESOURCE_EXHAUSTED",
                    ) {
                        tracing::warn!(
                            account_id = aid.0,
                            model = %model_id.as_str(),
                            error = %e,
                            "failed to mark live_limited_models"
                        );
                    }
                });
                // Drop explícito del JoinHandle (AGENTS.md §4.3).
                std::mem::drop(handle);
            }
            CoreError::RateLimited {
                provider: target.provider_id.to_string(),
                retry_after_ms: retry_ms,
                is_proxy_rotated,
            }
        } else {
            if status_code == 400 && body_str.contains("2013") {
                tracing::warn!(
                    status_code = status_code,
                    provider = %target.provider_id,
                    model = %dctx.model.model_id.as_str(),
                    error_body = %body_str,
                    openai_request_messages_count = req.openai_request.messages.len(),
                    openai_request_tools_count = req.openai_request.tools.as_ref().map_or(0, std::vec::Vec::len),
                    "MiniMax 2013 error: tool_call/tool_result mismatch."
                );
            }
            // El clasificador marca los errores de forma del request
            // para que el circuit breaker no los penalice.
            let class =
                crate::error_classification::classify_upstream_error(status_code, &body_str);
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

fn is_margin_no_healthy_sellers(
    provider: &str,
    status: u16,
    outcome: Option<&str>,
    body: &str,
) -> bool {
    crate::stages::executor::is_delegated_margin_provider(provider)
        && matches!(status, 502 | 503)
        && outcome == Some("retryable_no_healthy_sellers")
        && serde_json::from_str::<serde_json::Value>(body)
            .ok()
            .is_some_and(|v| {
                v.pointer("/error/code").and_then(serde_json::Value::as_str)
                    == Some("no_healthy_sellers")
            })
}

#[cfg(test)]
mod margin_retry_tests {
    use super::is_margin_no_healthy_sellers;

    #[test]
    fn only_the_configured_gateway_and_exact_structured_error_are_delegated() {
        let body = r#"{"error":{"code":"no_healthy_sellers"}}"#;
        let mark = Some("retryable_no_healthy_sellers");
        assert!(is_margin_no_healthy_sellers("upstreamy", 502, mark, body));
        assert!(is_margin_no_healthy_sellers("upstreamy", 503, mark, body));
        assert!(!is_margin_no_healthy_sellers("upstreamy", 502, None, body));
        assert!(!is_margin_no_healthy_sellers(
            "upstreamy",
            502,
            Some("ambiguous"),
            body
        ));
        assert!(!is_margin_no_healthy_sellers("upstreamy", 503, None, body));
        assert!(!is_margin_no_healthy_sellers(
            "upstreamy",
            503,
            Some("ambiguous"),
            body
        ));
        assert!(!is_margin_no_healthy_sellers("upstreamy", 400, mark, body));
        assert!(!is_margin_no_healthy_sellers("other", 503, mark, body));
        assert!(!is_margin_no_healthy_sellers(
            "upstreamy",
            503,
            mark,
            "no_healthy_sellers"
        ));
        assert!(!is_margin_no_healthy_sellers(
            "upstreamy",
            503,
            mark,
            r#"{"error":{"code":"minimum_discount_supply_cooldown"}}"#
        ));
    }
}
