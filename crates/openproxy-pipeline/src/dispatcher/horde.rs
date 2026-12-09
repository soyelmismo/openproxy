//! Caso especial aislado: dispatch para `horde` vision (interrogación de
//! imagen al endpoint público de AI Horde). Bifurca ANTES de la decisión
//! streaming/non-streaming del dispatcher principal.

use super::UpstreamDispatcher;
use super::types::{DispatchContext, DispatchParams};
use crate::PipelineResult;
use crate::translation::OpenAIResponse;
use openproxy_adapters::upstream::UpstreamRequest;
use openproxy_types::Model;
use openproxy_types::combos::ComboTarget;
use openproxy_types::error::CoreError;
use std::time::Instant;

/// Evaluada en `mod.rs::dispatch_upstream` antes de poblar headers.
pub(super) fn is_horde_vision_request(
    target: &ComboTarget,
    model: &Model,
    req: &crate::PipelineRequest,
) -> bool {
    target.provider_id.as_str() == "horde"
        && (openproxy_adapters::HordeAdapter::is_vision_model(model.model_id.as_str())
            || openproxy_adapters::HordeAdapter::extract_image_from_messages(
                &req.openai_request.messages,
            )
            .is_some())
}

impl UpstreamDispatcher {
    /// Bifurcación ortogonal al modo streaming: serializa la
    /// interrogación como `OpenAIResponse`, y opcionalmente como un stream
    /// SSE de 2 chunks.
    pub(super) async fn dispatch_horde_vision(
        &self,
        params: DispatchParams<'_>,
        dctx: DispatchContext<'_>,
        mut upstream_request: UpstreamRequest,
    ) -> PipelineResult {
        let DispatchParams {
            target,
            combo,
            req,
            model,
            headers,
            started,
            attempt,
            race_size,
            trace_id,
            ..
        } = params;

        if req.zdr
            && let Some(ref mut body) = upstream_request.body
        {
            let _ = openproxy_types::zdr::zeroize_bytes_if_unique(body);
        }

        let Some(source_image) = openproxy_adapters::HordeAdapter::extract_image_from_messages(
            &req.openai_request.messages,
        ) else {
            let err = CoreError::Validation(
                "No image found in request messages for Horde vision interrogation".into(),
            );
            return self
                .record_and_fail(
                    req,
                    combo,
                    target,
                    dctx.fail_ctx_code(&err, None, None, 400),
                )
                .await;
        };

        let send_start = Instant::now();
        let cancel_token = super::build_request_cancel_token(&req);
        let api_key = headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("apikey"))
            .map_or("", |(_, v)| v.as_str());
        let base_url = "https://aihorde.net/api/v2";

        let caption_res = openproxy_adapters::HordeAdapter::execute_interrogate(
            &self.config.upstream_client,
            base_url,
            api_key,
            &source_image,
            cancel_token,
        )
        .await;

        let connect_and_send_ms = send_start.elapsed().as_millis() as u64;

        let caption = match caption_res {
            Ok(c) => c,
            Err(e) => {
                return self
                    .record_and_fail(
                        req,
                        combo,
                        target,
                        dctx.fail_ctx_code(&e, Some(connect_and_send_ms), None, e.http_status()),
                    )
                    .await;
            }
        };

        let mut response_id = String::with_capacity(48);
        use std::fmt::Write;
        let _ = write!(
            &mut response_id,
            "chatcmpl_{}",
            uuid::Uuid::new_v4().simple()
        );

        let created = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let completion_tokens = (caption.len() / 4).max(1) as u32;
        let prompt_tokens = 10u32;
        let mut openai_response = OpenAIResponse {
            id: response_id.clone(),
            object: "chat.completion".to_string(),
            created,
            model: req.openai_request.model.clone(),
            choices: vec![openproxy_types::OpenAIChoice {
                index: 0,
                message: openproxy_types::OpenAIMessage {
                    role: "assistant".to_string(),
                    content: Some(serde_json::Value::String(caption.clone())),
                    name: None,
                    tool_call_id: None,
                    tool_calls: None,
                    extra: Default::default(),
                },
                finish_reason: Some("stop".to_string()),
            }],
            usage: Some(openproxy_types::OpenAIUsage {
                prompt_tokens,
                completion_tokens,
                total_tokens: prompt_tokens + completion_tokens,
                prompt_tokens_details: None,
            }),
        };

        if let Some(sink) = req.stream_sink.as_ref() {
            let chunk1 = serde_json::json!({
                "id": response_id,
                "object": "chat.completion.chunk",
                "created": created,
                "model": req.openai_request.model,
                "choices": [{
                    "index": 0,
                    "delta": {
                        "role": "assistant",
                        "content": caption
                    },
                    "finish_reason": null
                }]
            });
            let chunk2 = serde_json::json!({
                "id": response_id,
                "object": "chat.completion.chunk",
                "created": created,
                "model": req.openai_request.model,
                "choices": [{
                    "index": 0,
                    "delta": {},
                    "finish_reason": "stop"
                }]
            });
            let chunk1_str = serde_json::to_string(&chunk1).unwrap_or_default();
            let mut buf1 = String::with_capacity(chunk1_str.len() + 8);
            use std::fmt::Write;
            let _ = write!(&mut buf1, "data: {chunk1_str}\n\n");
            let chunk2_str = serde_json::to_string(&chunk2).unwrap_or_default();
            let mut buf2 = String::with_capacity(chunk2_str.len() + 8);
            let _ = write!(&mut buf2, "data: {chunk2_str}\n\n");

            let send_res = async {
                sink.send(bytes::Bytes::from(buf1)).await?;
                sink.send(bytes::Bytes::from(buf2)).await?;
                sink.send(crate::pipeline::SSE_DONE_BYTES).await
            }
            .await;
            if let Err(sink_err) = send_res {
                let (err, status) = super::unary::send::map_unary_sink_error(
                    sink_err,
                    *req.client_disconnected.borrow(),
                );
                return self
                    .record_and_fail(
                        req,
                        combo,
                        target,
                        dctx.fail_ctx_code(&err, Some(connect_and_send_ms), None, status),
                    )
                    .await;
            }
        }

        let total_ms_now = started.elapsed().as_millis() as u64;
        let effective_recording = self.tracker.is_recording() && !req.zdr;
        let request_headers_btm = if effective_recording {
            Some(crate::redact::redact_btreemap_sensitive(
                headers
                    .iter()
                    .map(|(k, v)| (k.to_owned(), v.to_owned()))
                    .collect::<std::collections::BTreeMap<String, String>>(),
            ))
        } else {
            None
        };

        if self.config.pii_config.pii_enabled
            && self.config.pii_config.pii_reversible
            && let Some(ref session) = *req.pii_session.lock()
        {
            session.restore_openai_response(&mut openai_response);
        }

        let resp_json =
            effective_recording.then(|| serde_json::to_value(&openai_response).unwrap_or_default());
        let is_client_response = !req.race_cancelled;
        let usage_tuple =
            match crate::usage_tracker::UsageRecordBuilder::new(&self.tracker, req, combo, target)
                .proxy_url(upstream_request.proxy)
                .proxy_status(upstream_request.proxy_status)
                .model_opt(Some(model))
                .err_opt(None)
                .connect_ms_opt(Some(connect_and_send_ms))
                .ttft_ms_opt(Some(connect_and_send_ms))
                .total_ms(total_ms_now)
                .status_code(200)
                .attempt(attempt)
                .race_size(race_size)
                .trace_id(trace_id.clone())
                .prompt_tokens_opt(Some(prompt_tokens))
                .completion_tokens_opt(Some(completion_tokens))
                .cached_tokens(None)
                .response_body_json(resp_json)
                .redact_logs(self.config.pii_config.pii_redact_logs)
                .request_headers(request_headers_btm)
                .response_headers(None)
                .is_streaming(false)
                .stream_complete(true)
                .client_response(is_client_response)
                .stop_reason(None)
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
            status_code: 200,
            error: None,
            final_response: Some(openai_response),
            attempts: attempt,
            usage_tuple,
        }
    }
}
