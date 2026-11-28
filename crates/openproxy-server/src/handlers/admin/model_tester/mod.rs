mod payloads;
pub(crate) use payloads::*;

use super::{AccountId, ApiError, AppState, CoreError, Deserialize, ModelRowId, core_models};
use axum::{
    Json,
    extract::{Path, State},
};

use super::models::resolve_adapter;

/// Attribution label of the synthetic key used for tester pipeline runs when
/// the caller has no admin identity (dev bypass, background callers, tests).
pub(crate) const INTERNAL_TESTER_KEY_LABEL: &str = "internal-tester";

/// Api key a tester run is attributed to: the caller's admin key when
/// present, else the lazily-created `internal-tester` key. The pipeline
/// refuses unattributed executions, so tester runs must never go keyless.
pub(crate) async fn resolve_tester_api_key_id(
    s: &AppState,
    caller_key_id: Option<i64>,
) -> Result<openproxy_types::ids::ApiKeyId, CoreError> {
    if let Some(id) = caller_key_id {
        return Ok(openproxy_types::ids::ApiKeyId(id));
    }
    let label = INTERNAL_TESTER_KEY_LABEL.to_string();
    let label_for_read = label.clone();
    let existing = s
        .db_pool()
        .spawn_read(move |r| {
            Ok(openproxy_core::api_keys::list(r)?
                .into_iter()
                .find(|k| k.label.as_deref() == Some(label_for_read.as_str()))
                .map(|k| k.id))
        })
        .await?;
    if let Some(id) = existing {
        return Ok(id);
    }
    s.db_pool()
        .spawn_write(move |w| {
            // Re-check inside the write lock: two concurrent callers may both
            // miss in the read phase.
            if let Some(k) = openproxy_core::api_keys::list(w)?
                .into_iter()
                .find(|k| k.label.as_deref() == Some(label.as_str()))
            {
                return Ok(k.id);
            }
            let (key, _plaintext) = openproxy_core::api_keys::create(
                w,
                openproxy_core::api_keys::CreateApiKeyInput {
                    label: Some(label),
                    scopes: vec!["chat".to_string()],
                    ..Default::default()
                },
                "system",
            )?;
            Ok(key.id)
        })
        .await
}
/// `POST /admin/models/:id/test` input
#[derive(Debug, Default, Deserialize)]
pub struct TestModelInput {
    pub account_id: Option<i64>,
    pub proxy_id: Option<String>,
}

/// Maximum number of characters from a failing response body that we
/// surface back to the dashboard.
pub const TEST_ERROR_BODY_MAX_CHARS: usize = 512;

/// Checks whether an `OpenAIResponse` from a model test produced real tokens.
/// Rejects dummy/empty completions (e.g. content=null/"", no tool_calls, no reasoning_content)
/// even if the upstream returned HTTP 200 or usage dummy tokens.
pub fn has_usable_tokens(resp: Option<&openproxy_types::OpenAIResponse>) -> bool {
    let Some(resp) = resp else {
        return false;
    };
    resp.choices.iter().any(|choice| {
        let msg = &choice.message;
        let has_content = match msg.content.as_ref() {
            Some(serde_json::Value::String(s)) => !s.trim().is_empty(),
            Some(serde_json::Value::Array(arr)) => arr.iter().any(|item| {
                item.get("text")
                    .and_then(|t| t.as_str())
                    .is_some_and(|s| !s.trim().is_empty())
            }),
            _ => false,
        };
        let has_tool_calls = msg.tool_calls.as_ref().is_some_and(|tc| !tc.is_empty());
        let has_reasoning = msg
            .extra
            .get("reasoning_content")
            .or_else(|| msg.extra.get("reasoning"))
            .and_then(|v| v.as_str())
            .is_some_and(|s| !s.trim().is_empty());

        has_content || has_tool_calls || has_reasoning
    })
}

/// The outcome of a single test ping.
#[derive(Debug, Clone)]
pub struct TestResult {
    pub row_id: i64,
    pub status: u16,
    pub elapsed_ms: u64,
    pub error_msg: Option<String>,
    pub skipped: bool,
    pub skip_reason: Option<String>,
}

impl TestResult {
    pub fn skipped(row_id: i64, reason: &str) -> Self {
        Self {
            row_id,
            status: 0,
            elapsed_ms: 0,
            error_msg: Some(reason.to_string()),
            skipped: true,
            skip_reason: Some(reason.to_string()),
        }
    }
}

/// Knobs that distinguish the per-row test path from the
/// per-combo fan-out.
#[derive(Debug, Clone, Copy, Default)]
pub struct TestOptions<'a> {
    pub in_combo_fanout: bool,
    /// Accounts this call may use, when the caller is testing a target that
    /// restricts them through `selected_accounts`. `None` leaves the set
    /// unrestricted.
    pub allowed_accounts: Option<&'a [AccountId]>,
}

pub async fn resolve_proxy_url_by_id(s: &AppState, pid: &str) -> Option<String> {
    let pool = std::sync::Arc::clone(s.db_pool());
    let pid = pid.to_string();
    tokio::task::spawn_blocking(move || {
        let r = pool.try_reader_for(std::time::Duration::from_secs(5))?;
        let p = openproxy_core::free_proxies::get_proxy(&r, &pid)
            .ok()
            .flatten()?;
        Some(format!(
            "{}://{}:{}",
            p.r#type.to_lowercase(),
            p.host,
            p.port
        ))
    })
    .await
    .ok()
    .flatten()
}

pub async fn parse_test_model_params(
    s: &AppState,
    body_bytes: &[u8],
) -> Result<(Option<AccountId>, Option<(String, String)>), ApiError> {
    if body_bytes.is_empty() {
        return Ok((None, None));
    }
    let input = serde_json::from_slice::<TestModelInput>(body_bytes)
        .map_err(|e| ApiError(CoreError::Parse(format!("Invalid JSON: {e}"))))?;
    let aid = input.account_id.map(AccountId::new);
    let proxy_override = match input.proxy_id.as_deref() {
        Some(pid) => {
            let purl = resolve_proxy_url_by_id(s, pid).await;
            purl.map(|u| (pid.to_string(), u))
        }
        None => None,
    };
    Ok((aid, proxy_override))
}

pub async fn test_model(
    State(s): State<AppState>,
    Path(model_row_id): Path<i64>,
    cancel_watch: Option<axum::Extension<crate::disconnect::CancelWatch>>,
    identity: Option<axum::Extension<super::auth::AdminIdentity>>,
    body_bytes: axum::body::Bytes,
) -> Result<Json<serde_json::Value>, ApiError> {
    let cancel_rx = cancel_watch.map(|axum::Extension(cw)| cw.rx);
    let (account_id, proxy_override) = parse_test_model_params(&s, &body_bytes).await?;
    let attribution =
        resolve_tester_api_key_id(&s, identity.and_then(|axum::Extension(i)| i.key_id()))
            .await
            .map_err(ApiError)?;

    let (r, debug_payload) = Box::pin(run_test_for_model(
        &s,
        model_row_id,
        account_id,
        proxy_override,
        attribution,
        TestOptions::default(),
        cancel_rx,
    ))
    .await;
    Ok(Json(serde_json::json!({
        "row_id": r.row_id,
        "status": r.status,
        "elapsed_ms": r.elapsed_ms,
        "error_msg": r.error_msg,
        "debug_payload": debug_payload,
    })))
}

pub async fn run_test_for_model(
    s: &AppState,
    model_row_id: i64,
    account_id: Option<AccountId>,
    proxy_override: Option<(String, String)>,
    attribution: openproxy_types::ids::ApiKeyId,
    opts: TestOptions<'_>,
    cancel_rx: Option<tokio::sync::watch::Receiver<Option<openproxy_types::CancelReason>>>,
) -> (TestResult, Option<serde_json::Value>) {
    let row_id = ModelRowId(model_row_id);
    let start = std::time::Instant::now();

    // 1. Load model row
    let model = match load_model_for_test(s, model_row_id).await {
        Ok(m) => m,
        Err(err_res) => return (err_res, None),
    };

    if !model.active && opts.in_combo_fanout {
        return (TestResult::skipped(model_row_id, "model is inactive"), None);
    }

    // 2. Resolve adapter
    let adapter = match resolve_adapter(s, &model.provider_id, s.adapters().as_slice()).await {
        Ok(a) => a,
        Err(err) => {
            return (
                test_error_result(model_row_id, err.http_status(), &err.to_string()),
                None,
            );
        }
    };

    // 3. Resolve account & credentials
    let (_account_id_opt, account_label, api_key, raw_account_opt) = match resolve_test_credentials(
        s,
        &model,
        model_row_id,
        account_id,
        opts.allowed_accounts,
        start,
    )
    .await
    {
        Ok(creds) => creds,
        Err(err_res) => return (err_res, None),
    };

    // 4. Build request
    let openai_req = build_test_openai_request(model.model_id.as_str());
    let effective_target_format =
        resolve_effective_target_format(adapter.format(), model.target_format);
    let inferred_type = openproxy_types::capabilities::infer_model_type(model.model_id.as_str());
    let effective_type = openproxy_types::capabilities::resolve_effective_model_type(
        &model.model_type,
        model.custom,
        inferred_type,
    );
    let is_audio = effective_type == "audio";
    let is_stt = is_audio
        && (openproxy_types::capabilities::is_stt_model(model.model_id.as_str())
            || !model.model_id.as_str().contains("tts"));
    let is_tts = is_audio && !is_stt;
    let is_embedding = effective_type == "embedding";
    let is_image = effective_type == "image";
    let is_decision = effective_type == "decision"
        || effective_target_format == openproxy_core::models::TargetFormat::SystemOne;

    let effective_proxy = if let Some((_, ref purl)) = proxy_override {
        Some(purl.clone())
    } else {
        openproxy_core::free_proxies::resolve_active_proxy(
            s.db_pool(),
            &model.provider_id,
            _account_id_opt,
        )
        .await
        .unwrap_or(None)
    };

    let (status, error_msg, elapsed_ms, debug_payload) = if is_stt
        || is_embedding
        || is_image
        || is_tts
        || is_decision
    {
        let (url, body_value, multipart_opt): (
            String,
            serde_json::Value,
            Option<(String, bytes::Bytes)>,
        ) = if is_stt {
            build_stt_test_payload(&adapter, &model)
        } else if is_decision {
            let (u, v) = build_decision_test_payload(&adapter, &model);
            (u, v, None)
        } else {
            let (u, v) = build_audio_or_specialized_payload(
                &adapter,
                &model,
                is_embedding,
                is_image,
                is_tts,
                effective_target_format,
            );
            (u, v, None)
        };

        let custom_meta = build_custom_provider_meta(
            model.provider_id.as_str(),
            raw_account_opt.as_ref(),
            &api_key,
        );
        let headers = adapter.build_headers(&api_key, effective_target_format, &model.model_id);

        let dummy_target = openproxy_types::context::ResolvedTarget {
            target: openproxy_types::combos::ComboTarget {
                id: openproxy_types::ids::ComboTargetId(0),
                combo_id: openproxy_types::ids::ComboId(0),
                provider_id: openproxy_types::ids::ProviderId::new(model.provider_id.as_str()),
                account_id: _account_id_opt,
                model_row_id: Some(model.row_id),
                sub_combo_id: None,
                priority_order: 0,
                weight: 1,
                active: true,
                rate_limit_scope: openproxy_types::providers::RateLimitScope::Account,
                cooldown_mode: None,
                cooldown_base_secs: None,
                cooldown_max_secs: None,
                cooldown_factor: None,
                thinking_effort: None,
                description: None,
                selected_accounts: None,
                client_profile: None,
                inherited_target_id: None,
            },
            model: model.clone(),
            api_key: api_key.clone(),
            api_key_label: Some(account_label.clone()),
            custom_meta,
        };

        let mut req = if let Some((content_type, body_bytes)) = multipart_opt {
            openproxy_adapters::upstream::UpstreamRequest::post_multipart(
                &url,
                &content_type,
                body_bytes,
            )
        } else {
            let wrapped_res = serde_json::to_vec(&body_value)
                .map_err(|e| format!("failed to serialize request: {e}"))
                .and_then(|b| {
                    adapter
                        .wrap_request_body(
                            bytes::Bytes::from(b),
                            effective_target_format,
                            &dummy_target.model.model_id,
                            &dummy_target,
                        )
                        .map_err(|e| format!("failed to wrap request: {e}"))
                });

            match wrapped_res {
                Ok(wrapped) => {
                    openproxy_adapters::upstream::UpstreamRequest::post_json(&url, wrapped)
                }
                Err(err_msg) => {
                    return (test_error_result(model_row_id, 500, &err_msg), None);
                }
            }
        };
        req.proxy = effective_proxy.clone();
        for (k, v) in &headers {
            if is_stt && k.eq_ignore_ascii_case("content-type") {
                continue;
            }
            if let Ok(hn) = axum::http::HeaderName::from_bytes(k.as_bytes())
                && let Ok(hv) = axum::http::HeaderValue::from_str(v)
            {
                req.headers.insert(hn, hv);
            }
        }

        // SECURITY: the debug payload is returned to the dashboard and
        // may be copied into bug reports. Credential-bearing headers
        // (`Authorization`, `x-goog-api-key`, `x-api-key`, `api-key`, …)
        // are redacted with the same allowlist used for persisted
        // `usage.request_headers`, so a `manage` key cannot be used to
        // read every upstream secret through the model tester.
        let request_headers_map = if opts.in_combo_fanout {
            None
        } else {
            Some(openproxy_pipeline::redact::redact_sensitive_headers(
                &req.headers,
            ))
        };

        let cancel = openproxy_adapters::upstream::CancellationToken::new();
        if let Some(mut rx) = cancel_rx {
            let rx_cancel = openproxy_adapters::upstream::CancellationToken::clone(&cancel);
            tokio::spawn(async move {
                if rx.borrow().is_some() {
                    rx_cancel.cancel();
                    return;
                }
                while rx.changed().await.is_ok() {
                    if rx.borrow().is_some() {
                        rx_cancel.cancel();
                        return;
                    }
                }
            });
        }

        let profile = openproxy_adapters::upstream::TimeoutProfile::Custom(
            openproxy_adapters::upstream::ResolvedTimeouts {
                dns_ms: 2000,
                dial_ms: 5000,
                tls_ms: 5000,
                write_ms: 5000,
                headers_ms: 15000,
                body_chunk_ms: 5000,
                total_ms: 15000,
            },
        );

        #[cfg(feature = "laya-engine")]
        let laya_inprocess = is_decision
            && model.provider_id.as_str() == "laya"
            && openproxy_adapters::laya_engine::is_enabled();
        #[cfg(not(feature = "laya-engine"))]
        let laya_inprocess = false;

        // Combo fan-out suppresses `debug_payload` (redaction), so the
        // decision verdict must come from the actual upstream body, not
        // from the debug payload.
        let mut decision_ok = false;
        let (status, error_msg, elapsed_ms, debug_payload) = if laya_inprocess {
            #[cfg(feature = "laya-engine")]
            {
                let start_req = std::time::Instant::now();
                let req_res = serde_json::from_value::<openproxy_types::systemone::SystemOneRequest>(
                    body_value.clone(),
                );
                let eval_res = match req_res {
                    Ok(s1_req) => tokio::task::spawn_blocking(move || {
                        openproxy_adapters::laya_engine::execute_decision(&s1_req)
                    })
                    .await
                    .map_err(|e| CoreError::Internal(format!("laya_engine join error: {e}")))
                    .and_then(|res| res),
                    Err(e) => Err(CoreError::Parse(format!("invalid request: {e}"))),
                };
                let elapsed_ms = start_req.elapsed().as_millis() as u64;
                let (status, error_msg, resp_val) = match eval_res {
                    Ok(resp) => (200, None, serde_json::to_value(&resp).ok()),
                    Err(e) => (
                        e.http_status(),
                        Some(e.to_string()),
                        Some(serde_json::json!({ "error": e.to_string() })),
                    ),
                };
                let debug_payload = Some(serde_json::json!({
                    "engine": "isolated worker (C FFI)",
                    "request_body": body_value,
                    "response_body": resp_val,
                }));
                (status, error_msg, elapsed_ms, debug_payload)
            }
            #[cfg(not(feature = "laya-engine"))]
            {
                unreachable!()
            }
        } else {
            let start_req = std::time::Instant::now();
            let result = s.upstream_client().call(req, profile, cancel).await;
            let elapsed_ms = start_req.elapsed().as_millis() as u64;

            let mut debug_payload = request_headers_map.map(|req_headers| {
                serde_json::json!({
                    "request_headers": req_headers,
                    "request_url": url,
                    "request_body": body_value,
                    "proxy_used": effective_proxy.clone(),
                })
            });

            let (status, error_msg) = match result {
                Ok(response) => {
                    let status = response.status.as_u16();
                    if status >= 400 {
                        let body = response.collect().await.unwrap_or_default();
                        let text = String::from_utf8_lossy(&body);
                        if let Some(dp) = debug_payload.as_mut() {
                            dp["response_body"] = serde_json::from_str(&text)
                                .unwrap_or_else(|_| serde_json::json!(text.to_string()));
                        }
                        let truncated: String =
                            text.chars().take(TEST_ERROR_BODY_MAX_CHARS).collect();
                        (status, Some(truncated))
                    } else {
                        let body = response.collect().await.unwrap_or_default();
                        let text = String::from_utf8_lossy(&body);
                        if let Some(dp) = debug_payload.as_mut() {
                            dp["response_body"] = serde_json::from_str(&text)
                                .unwrap_or_else(|_| serde_json::json!(text.to_string()));
                        }
                        decision_ok = serde_json::from_str::<serde_json::Value>(&text)
                            .map(|v| {
                                v.get("answers")
                                    .and_then(|a| a.as_object())
                                    .is_some_and(|m| !m.is_empty())
                                    || v.get("decision").is_some()
                            })
                            .unwrap_or(false);
                        (status, None)
                    }
                }
                Err(e) => (0, Some(format!("{e:?}"))),
            };
            (status, error_msg, elapsed_ms, debug_payload)
        };

        let (status, error_msg, debug_payload) = if is_decision {
            let has_decision_tokens = decision_ok
                || debug_payload
                    .as_ref()
                    .and_then(|dp| dp.get("response_body"))
                    .is_some_and(|rb| {
                        rb.get("answers")
                            .and_then(|a| a.as_object())
                            .is_some_and(|m| !m.is_empty())
                            || rb.get("decision").is_some()
                    });
            if status == 200 && !has_decision_tokens {
                (
                    502,
                    Some("upstream returned 200 but produced no decision answers".to_string()),
                    debug_payload,
                )
            } else {
                (status, error_msg, debug_payload)
            }
        } else if is_embedding {
            let has_embedding_data = debug_payload
                .as_ref()
                .and_then(|dp| dp.get("response_body"))
                .is_some_and(|rb| {
                    rb.get("data")
                        .and_then(|d| d.as_array())
                        .is_some_and(|arr| !arr.is_empty())
                        || rb.get("embedding").is_some()
                });
            if status == 200 && !has_embedding_data {
                (
                    502,
                    Some("upstream returned 200 but produced no embedding data".to_string()),
                    debug_payload,
                )
            } else {
                (status, error_msg, debug_payload)
            }
        } else if is_image {
            let has_image_data = debug_payload
                .as_ref()
                .and_then(|dp| dp.get("response_body"))
                .is_some_and(|rb| {
                    rb.get("data")
                        .and_then(|d| d.as_array())
                        .is_some_and(|arr| !arr.is_empty())
                        || rb.get("image").is_some()
                });
            if status == 200 && !has_image_data {
                (
                    502,
                    Some("upstream returned 200 but produced no image data".to_string()),
                    debug_payload,
                )
            } else {
                (status, error_msg, debug_payload)
            }
        } else if is_stt {
            let has_stt_text = debug_payload
                .as_ref()
                .and_then(|dp| dp.get("response_body"))
                .is_some_and(|rb| {
                    rb.get("text")
                        .and_then(|t| t.as_str())
                        .is_some_and(|s| !s.trim().is_empty())
                });
            if status == 200 && !has_stt_text {
                (
                    502,
                    Some("upstream returned 200 but produced no transcription text".to_string()),
                    debug_payload,
                )
            } else {
                (status, error_msg, debug_payload)
            }
        } else {
            (status, error_msg, debug_payload)
        };

        let error_msg = error_msg.map(|msg| {
            if let Some(ref purl) = effective_proxy {
                if !msg.contains(purl) {
                    format!("{msg} (via proxy {purl})")
                } else {
                    msg
                }
            } else {
                msg
            }
        });

        if (status >= 400 || status == 0) && effective_proxy.is_some() {
            let is_connect = status == 0;
            let _ = openproxy_core::free_proxies::report_proxy_failure(
                s.db_pool(),
                &model.provider_id,
                _account_id_opt,
                is_connect,
            )
            .await;
        }

        (status, error_msg, elapsed_ms, debug_payload)
    } else {
        let custom_meta = build_custom_provider_meta(
            model.provider_id.as_str(),
            raw_account_opt.as_ref(),
            &api_key,
        );

        let dummy_target = openproxy_types::context::ResolvedTarget {
            target: openproxy_types::combos::ComboTarget {
                id: openproxy_types::ids::ComboTargetId(0),
                combo_id: openproxy_types::ids::ComboId(0),
                provider_id: openproxy_types::ids::ProviderId::new(model.provider_id.as_str()),
                account_id: _account_id_opt,
                model_row_id: Some(model.row_id),
                sub_combo_id: None,
                priority_order: 0,
                weight: 1,
                active: true,
                rate_limit_scope: openproxy_types::providers::RateLimitScope::Account,
                cooldown_mode: None,
                cooldown_base_secs: None,
                cooldown_max_secs: None,
                cooldown_factor: None,
                thinking_effort: None,
                description: None,
                selected_accounts: None,
                client_profile: None,
                inherited_target_id: None,
            },
            model: model.clone(),
            api_key: api_key.clone(),
            api_key_label: Some(account_label.clone()),
            custom_meta,
        };

        let mut req_headers = std::collections::BTreeMap::new();
        req_headers.insert("user-agent".to_string(), "openproxy-tester".to_string());

        let (_dummy_tx, dummy_rx) = tokio::sync::watch::channel(None);
        let client_disconnected = cancel_rx.unwrap_or(dummy_rx);

        let pipeline_req = openproxy_pipeline::PipelineRequest {
            request_id: openproxy_types::ids::RequestId::new(),
            trace_id: openproxy_types::ids::TraceId::new(),
            combo_id: openproxy_types::ids::ComboId(0),
            openai_request: std::sync::Arc::new(openai_req.clone()),
            client_disconnected,
            stream_sink: None,
            api_key_id: Some(attribution),
            race_cancel: None,
            combo_override: None,
            targets_override: None,
            request_headers: req_headers.clone(),
            request_body_json: None,
            race_cancelled: false,
            endpoint_kind: openproxy_types::endpoint::EndpointKind::Chat,
            compressed_messages: std::sync::Arc::new(std::sync::OnceLock::new()),
            active_system_prefix: None,
            pii_session: std::sync::Arc::new(parking_lot::Mutex::new(None)),
            compression_stats: std::sync::Arc::new(parking_lot::Mutex::new(None)),
            proxy_override,
            pinned_adapters: Default::default(),
        };

        let start_req = std::time::Instant::now();
        let pipeline = crate::services::pipeline_runner::PipelineRunner::build_pipeline(s);
        let pipeline_res = pipeline
            .execute_test_target(pipeline_req, dummy_target)
            .await;
        let elapsed_ms = start_req.elapsed().as_millis() as u64;

        let (status, error_msg) = if matches!(pipeline_res.error, Some(CoreError::Cancelled(_))) {
            (0, Some("Cancel".to_string()))
        } else if let Some(ref err) = pipeline_res.error {
            let status = err.http_status();
            let err_str = err.to_string();
            let truncated: String = err_str.chars().take(TEST_ERROR_BODY_MAX_CHARS).collect();
            (status, Some(truncated))
        } else if !has_usable_tokens(pipeline_res.final_response.as_ref()) {
            (
                    502,
                    Some(
                        "upstream returned 200 but produced no real tokens (empty content, no reasoning, no tool calls)"
                            .to_string(),
                    ),
                )
        } else {
            (pipeline_res.status_code, None)
        };

        let diagnostic_url = if model.provider_id.as_str() == "zai" {
            match _account_id_opt {
                Some(aid) => {
                    let master_key = std::sync::Arc::clone(s.master_key());
                    let latest = s
                        .db_pool()
                        .spawn_read(move |r| {
                            openproxy_db::accounts::get(r, aid, master_key.as_ref())
                        })
                        .await
                        .ok()
                        .flatten();
                    latest.and_then(|account| {
                        let now = openproxy_types::now_unix_secs_str()
                            .parse::<u64>()
                            .unwrap_or(0);
                        openproxy_adapters::adapters::zai::resolve_zai_inference_route(
                            &account,
                            &api_key,
                            model.model_id.as_str(),
                            now,
                            &adapter.config().base_url,
                        )
                        .ok()
                        .map(|route| route.url)
                    })
                }
                None => None,
            }
        } else {
            Some(adapter.build_chat_url_for_account(
                effective_target_format,
                &model.model_id,
                &account_label,
            ))
        };
        let debug_payload = if opts.in_combo_fanout {
            None
        } else {
            let response_body = if let Some(ref resp) = pipeline_res.final_response {
                serde_json::to_value(resp).unwrap_or_default()
            } else if let Some(ref err) = pipeline_res.error {
                serde_json::json!({ "error": err.to_string() })
            } else {
                serde_json::Value::Null
            };
            Some(serde_json::json!({
                "request_headers": req_headers,
                "request_url": diagnostic_url,
                "request_body": openai_req,
                "response_body": response_body,
                "proxy_used": effective_proxy.clone(),
            }))
        };

        (status, error_msg, elapsed_ms, debug_payload)
    };

    let mut error_msg = error_msg;
    if let (Some(err), Some(purl)) = (&mut error_msg, &effective_proxy)
        && !err.contains(purl)
    {
        *err = format!("{err} (via proxy {purl})");
    }

    if !opts.in_combo_fanout {
        let status_i32 = i32::from(status);
        let pool = std::sync::Arc::clone(s.db_pool());
        let set_result = tokio::task::spawn_blocking(move || -> Result<(), String> {
            let w = pool
                .try_writer_for(std::time::Duration::from_secs(5))
                .ok_or_else(|| "writer lock timeout".to_string())?;
            core_models::set_test_status(&w, row_id, status_i32).map_err(|e| e.to_string())
        })
        .await
        .unwrap_or_else(|e| Err(format!("spawn failed: {e}")));
        if let Err(msg) = set_result {
            let mut err_res = test_error_result(model_row_id, 500, &msg);
            err_res.elapsed_ms = elapsed_ms;
            return (err_res, None);
        }
    }

    (
        TestResult {
            row_id: model_row_id,
            status,
            elapsed_ms,
            error_msg,
            skipped: false,
            skip_reason: None,
        },
        debug_payload,
    )
}
