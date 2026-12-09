use super::*;
use openproxy_types::OpenAIRequest;
use openproxy_types::combos::{Combo, ComboTarget};
use openproxy_types::error::CoreError;
use openproxy_types::ids::{ComboId, RequestId, TraceId};
use std::sync::Arc;

fn make_test_builder<'a>(
    tracker: &'a UsageTracker,
    combo: &'a Combo,
    target: &'a ComboTarget,
) -> UsageRecordBuilder<'a> {
    let (_tx, rx) = tokio::sync::watch::channel(None);
    let req = test_pipeline_request("test-model", vec![], rx);
    UsageRecordBuilder::new(tracker, req, combo, target)
}

fn make_test_combo_and_target() -> (Combo, ComboTarget) {
    let combo: Combo = serde_json::from_value(serde_json::json!({
        "id": 1,
        "name": "test",
        "strategy": "priority",
        "race_size": 1,
        "created_at": "2026-01-01"
    }))
    .unwrap();

    let target: ComboTarget = serde_json::from_value(serde_json::json!({
        "id": 1,
        "combo_id": 1,
        "provider_id": "test",
        "priority_order": 0
    }))
    .unwrap();

    (combo, target)
}

fn make_test_tracker() -> UsageTracker {
    let conn_arc = Arc::new(parking_lot::Mutex::new(
        openproxy_db::testing::open_in_memory(),
    ));
    let repo = Arc::new(crate::repository::SqlitePipelineRepository::new(
        Arc::clone(&conn_arc),
    ));
    UsageTracker {
        conn: Arc::clone(&conn_arc),
        background_tx: tokio::sync::mpsc::channel(1).0,
        record_bodies_and_headers: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        selection_registry: Arc::new(openproxy_types::SelectionRegistry::new()),
        cooldown_secs: 60,
        cooldown_max_secs: 3600,
        cooldown_factor: 2,
        repo: Arc::clone(&repo) as Arc<dyn crate::repository::PipelineRepository>,
        coordinator: None,
    }
}

/// Canonical test `PipelineRequest`: the boilerplate every site shares,
/// parameterised over the three things tests vary (model, messages and the
/// disconnect watch receiver).
fn test_pipeline_request(
    model: &str,
    messages: Vec<openproxy_types::OpenAIMessage>,
    client_disconnected: tokio::sync::watch::Receiver<Option<openproxy_types::CancelReason>>,
) -> PipelineRequest {
    PipelineRequest {
        request_id: RequestId::new(),
        trace_id: TraceId::new(),
        combo_id: ComboId(1),
        openai_request: Arc::new(OpenAIRequest {
            model: model.into(),
            messages,
            stream: false,
            temperature: None,
            max_tokens: None,
            top_p: None,
            stop: None,
            tools: None,
            tool_choice: None,
            top_k: None,
            user: None,
            extra: serde_json::Map::new(),
        }),
        client_disconnected,
        stream_sink: None,
        api_key_id: None,
        combo_override: None,
        targets_override: None,
        request_headers: std::sync::Arc::new(std::collections::BTreeMap::new()),
        request_body_json: None,
        race_cancelled: false,
        race_cancel: None,
        endpoint_kind: openproxy_types::endpoint::EndpointKind::Chat,
        compressed_messages: Arc::new(std::sync::OnceLock::new()),
        active_system_prefix: None,
        pii_session: Arc::new(parking_lot::Mutex::new(None)),
        compression_stats: Arc::new(parking_lot::Mutex::new(None)),
        proxy_override: None,
        pinned_adapters: Default::default(),
        zdr: false,
    }
}

async fn pending_jobs(tracker: &UsageTracker) -> Vec<crate::worker::BackgroundJob> {
    let conn = Arc::clone(&tracker.conn);
    tokio::task::spawn_blocking(move || {
        openproxy_db::usage_journal::pending(&conn.lock(), 128)
            .unwrap()
            .into_iter()
            .map(|(_, payload)| serde_json::from_str(&payload).unwrap())
            .collect()
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn cancelled_usage_records_bpe_and_tools_without_calling_them_reported() {
    let mut tracker = make_test_tracker();
    let (sender, mut receiver) = tokio::sync::mpsc::channel(2);
    tracker.background_tx = sender;
    let (combo, target) = make_test_combo_and_target();
    let mut builder = make_test_builder(&tracker, &combo, &target);
    let request = Arc::make_mut(&mut builder.req.openai_request);
    *request = serde_json::from_value(serde_json::json!({
        "messages": [{"role":"user", "content":"Hello world"}],
        "tools": [{"type":"function", "function":{"name":"lookup", "description":"find the invoice ".repeat(100)}}]
    })).unwrap();
    let expected =
        openproxy_compression::token_estimate::estimate_request_prompt_tokens(request, None);
    assert!(expected > 100);
    let err = CoreError::Cancelled(openproxy_types::CancelReason::ClientDisconnected);
    builder.err(&err).status_code(499).record().await.unwrap();
    assert!(receiver.try_recv().is_ok());
    let jobs = pending_jobs(&tracker).await;
    let crate::worker::BackgroundJob::RecordAttempt { usage_input, .. } = &jobs[0] else {
        panic!("missing usage");
    };
    assert_eq!(usage_input.prompt_tokens, Some(expected));
    assert!(usage_input.has_flag(openproxy_types::usage::USAGE_FLAG_PROMPT_ESTIMATED));
    assert_eq!(usage_input.status_code, 499);
    assert_eq!(
        usage_input.error_msg.as_deref(),
        Some("cancelled: client_disconnected")
    );
}

#[tokio::test]
async fn cancelled_usage_keeps_upstream_count_instead_of_bpe_estimate() {
    let mut tracker = make_test_tracker();
    let (sender, mut receiver) = tokio::sync::mpsc::channel(2);
    tracker.background_tx = sender;
    let (combo, target) = make_test_combo_and_target();
    let err = CoreError::Cancelled(openproxy_types::CancelReason::ClientDisconnected);
    make_test_builder(&tracker, &combo, &target)
        .err(&err)
        .status_code(499)
        .prompt_tokens_opt(Some(130000))
        .record()
        .await
        .unwrap();
    assert!(receiver.try_recv().is_ok());
    let jobs = pending_jobs(&tracker).await;
    let crate::worker::BackgroundJob::RecordAttempt { usage_input, .. } = &jobs[0] else {
        panic!("missing usage");
    };
    assert_eq!(usage_input.prompt_tokens, Some(130000));
    assert!(!usage_input.has_flag(openproxy_types::usage::USAGE_FLAG_PROMPT_ESTIMATED));
}

#[tokio::test]
async fn explicit_zero_prompt_and_completion_are_observed_not_estimated() {
    let mut tracker = make_test_tracker();
    let (sender, mut receiver) = tokio::sync::mpsc::channel(2);
    tracker.background_tx = sender;
    let (combo, target) = make_test_combo_and_target();
    let builder = make_test_builder(&tracker, &combo, &target);
    builder
        .status_code(200)
        .prompt_tokens_opt(Some(0))
        .completion_tokens_opt(Some(0))
        .record()
        .await
        .unwrap();
    assert!(receiver.try_recv().is_ok());
    let jobs = pending_jobs(&tracker).await;
    let crate::worker::BackgroundJob::RecordAttempt { usage_input, .. } = &jobs[0] else {
        panic!("missing usage");
    };
    assert_eq!(usage_input.prompt_tokens, Some(0));
    assert_eq!(usage_input.completion_tokens, Some(0));
    assert!(!usage_input.has_flag(openproxy_types::usage::USAGE_FLAG_PROMPT_ESTIMATED));
    assert!(!usage_input.has_flag(openproxy_types::usage::USAGE_FLAG_COMPLETION_ESTIMATED));
}

#[tokio::test]
async fn unary_bpe_fallback_keeps_estimation_flags_in_usage_log() {
    let mut tracker = make_test_tracker();
    let (sender, mut receiver) = tokio::sync::mpsc::channel(2);
    tracker.background_tx = sender;
    let (combo, target) = make_test_combo_and_target();
    let builder = make_test_builder(&tracker, &combo, &target);
    let mut response: openproxy_types::OpenAIResponse = serde_json::from_value(serde_json::json!({
        "id":"test", "object":"chat.completion", "created":0, "model":"test",
        "choices":[{"index":0,"message":{"role":"assistant","content":"Hello world"},"finish_reason":"stop"}]
    })).unwrap();
    let fill = crate::dispatcher::unary::ensure_usage_populated(
        &mut response,
        &builder.req.openai_request,
        None,
        crate::dispatcher::translation::UsagePresence::none(),
        openproxy_compression::token_estimate::PromptRail::Translated,
    );
    let usage = response.usage.unwrap();
    builder
        .status_code(200)
        .prompt_tokens_opt(Some(usage.prompt_tokens))
        .completion_tokens_opt(Some(usage.completion_tokens))
        .usage_estimated(fill.estimated)
        .record()
        .await
        .unwrap();
    assert!(receiver.try_recv().is_ok());
    let jobs = pending_jobs(&tracker).await;
    let crate::worker::BackgroundJob::RecordAttempt { usage_input, .. } = &jobs[0] else {
        panic!("missing usage");
    };
    assert!(usage_input.has_flag(openproxy_types::usage::USAGE_FLAG_PROMPT_ESTIMATED));
    assert!(usage_input.has_flag(openproxy_types::usage::USAGE_FLAG_COMPLETION_ESTIMATED));
    assert_eq!(usage_input.completion_tokens, Some(2));
}

#[test]
fn compute_completion_tokens_reported_by_upstream() {
    let tracker = make_test_tracker();
    let (combo, target) = make_test_combo_and_target();

    let mut builder = make_test_builder(&tracker, &combo, &target);
    builder.completion_tokens = Some(42);
    assert_eq!(builder.compute_completion_tokens(), (Some(42), false));
}

#[test]
fn compute_completion_tokens_fallback_for_tool_calls() {
    let tracker = make_test_tracker();
    let (combo, target) = make_test_combo_and_target();

    let mut builder = make_test_builder(&tracker, &combo, &target);
    builder.completion_tokens = None;
    builder.response_body_json = Some(serde_json::json!({
        "choices": [{
            "finish_reason": "tool_calls",
            "index": 0,
            "message": {
                "content": null,
                "role": "assistant",
                "tool_calls": [{
                    "id": "call_1",
                    "type": "function",
                    "function": {
                        "name": "delegate",
                        "arguments": "{\"tasks\":[{\"context\":\"Investigación read-only\"}]}"
                    }
                }]
            }
        }]
    }));

    let (tokens, estimated) = builder.compute_completion_tokens();
    assert!(estimated);
    assert!(tokens.is_some_and(|t| t >= 10));
}

#[test]
fn compute_completion_tokens_explicit_zero_is_observed_not_absent() {
    let tracker = make_test_tracker();
    let (combo, target) = make_test_combo_and_target();

    let mut builder = make_test_builder(&tracker, &combo, &target);
    builder.completion_tokens = Some(0);
    builder.response_body_json = Some(serde_json::json!({
        "choices": [{
            "finish_reason": "tool_calls",
            "index": 0,
            "message": {
                "content": null,
                "role": "assistant",
                "tool_calls": [{
                    "id": "call_1",
                    "type": "function",
                    "function": {
                        "name": "search",
                        "arguments": "{\"query\": \"rust\"}"
                    }
                }]
            }
        }]
    }));

    // An explicit upstream zero is a valid observation: it must not be
    // silently replaced by a heuristic estimate in the persisted record.
    assert_eq!(builder.compute_completion_tokens(), (Some(0), false));
}

#[tokio::test]
async fn test_concurrent_compression_stats_isolation() {
    let conn_arc = Arc::new(parking_lot::Mutex::new(
        rusqlite::Connection::open_in_memory().unwrap(),
    ));
    let cfg = crate::PipelineConfig {
        defaults: crate::timeouts::Timeouts::from_config(
            &openproxy_types::config::TimeoutsConfig::default(),
        ),
        racing: openproxy_types::config::RacingConfig::default(),
        retries: openproxy_types::config::RetriesConfig::default(),
        max_attempts: 1,
        master_key: Arc::new(openproxy_db::secrets::MasterKey::generate().unwrap()),
        adapters: Arc::new(vec![]),
        cooldown_secs: 60,
        cooldown_max_secs: 3600,
        cooldown_factor: 2,
        upstream_client: openproxy_adapters::upstream::UpstreamClient::new(),
        oauth_provider_registry: None,
        compression_mode: openproxy_compression::CompressionMode::Lite,
        idle_chunk_retryable: false,
        quota_protection: openproxy_types::config::QuotaProtectionConfig::default(),
        pii_config: openproxy_types::config::PiiConfig::default(),
        modality_routing: openproxy_types::config::ModalityRoutingConfig::default(),
        error_masking: openproxy_types::config::TargetErrorMaskingConfig::default(),
        background_tx: tokio::sync::mpsc::channel(1).0,
    };
    let pipeline = crate::Pipeline::new(conn_arc, cfg);

    // Request 1: compressible (> 1000 chars with multiple redundant spaces)
    let compressible_content = "hello   world   this   is   a   test   ".repeat(50);
    let (_tx1, rx1) = tokio::sync::watch::channel(None);
    let req1 = test_pipeline_request(
        "model-compressible",
        vec![openproxy_types::OpenAIMessage {
            role: "user".into(),
            content: Some(serde_json::Value::String(compressible_content)),
            name: None,
            tool_calls: None,
            tool_call_id: None,
            extra: serde_json::Map::new(),
        }],
        rx1,
    );

    // Request 2: uncompressible (short message < 1000 chars)
    let (_tx2, rx2) = tokio::sync::watch::channel(None);
    let req2 = test_pipeline_request(
        "model-uncompressed",
        vec![openproxy_types::OpenAIMessage {
            role: "user".into(),
            content: Some(serde_json::Value::String("short text".into())),
            name: None,
            tool_calls: None,
            tool_call_id: None,
            extra: serde_json::Map::new(),
        }],
        rx2,
    );

    let ctx1 = crate::context::PipelineContext::new(req1.clone(), pipeline.clone());
    let ctx2 = crate::context::PipelineContext::new(req2.clone(), pipeline.clone());

    let task1 = tokio::spawn(async move {
        crate::stages::target::prefix::prepare_messages_for_formatting(&ctx1);
    });
    let task2 = tokio::spawn(async move {
        crate::stages::target::prefix::prepare_messages_for_formatting(&ctx2);
    });

    let (res1, res2) = tokio::join!(task1, task2);
    res1.unwrap();
    res2.unwrap();

    let stats1_guard = req1.compression_stats.lock();
    assert!(stats1_guard.is_some(), "req1 should have compression stats");
    let stats1 = stats1_guard.as_ref().unwrap();
    assert!(
        stats1.savings_pct_opt().is_some_and(|pct| pct > 0.0),
        "req1 must record positive compression savings pct"
    );
    assert!(
        stats1.techniques_csv().is_some(),
        "req1 must record applied techniques"
    );

    let stats2_guard = req2.compression_stats.lock();
    assert!(stats2_guard.is_some(), "req2 should have compression stats");
    let stats2 = stats2_guard.as_ref().unwrap();
    assert_eq!(
        stats2.savings_pct_opt(),
        None,
        "req2 must NOT have savings pct (zero cross-contamination)"
    );
    assert_eq!(
        stats2.techniques_csv(),
        None,
        "req2 must NOT have techniques (zero cross-contamination)"
    );
}

#[tokio::test(flavor = "current_thread")]
async fn client_result_error_does_not_block_tokio_worker_on_writer_lock() {
    let conn = openproxy_db::test_db::open_in_memory();
    conn.execute(
        "INSERT OR REPLACE INTO providers(id, name, base_url, format, auth_type, sanitize_errors) \
         VALUES ('mask-test', 'MaskTest', 'http://localhost', 'openai', 'bearer', 1)",
        [],
    )
    .unwrap();
    let shared = Arc::new(parking_lot::Mutex::new(conn));
    let (locked_tx, locked_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let holder_conn = Arc::clone(&shared);
    let holder = std::thread::spawn(move || {
        let _guard = holder_conn.lock();
        let _ = locked_tx.send(());
        let _ = release_rx.recv();
    });
    locked_rx.recv().unwrap();
    let err = CoreError::upstream_error_classified(
        503,
        "mask-test",
        "m",
        "secret upstream body",
        false,
        openproxy_types::UpstreamErrorClass::Generic,
    );
    let conn_clone = Arc::clone(&shared);
    let task = tokio::spawn(async move {
        client_result_error(
            conn_clone,
            openproxy_types::ids::ComboId(1),
            &openproxy_types::ids::ProviderId::new("mask-test"),
            &err,
            false,
        )
        .await
    });
    // Yield on the single-threaded runtime while the writer lock is held:
    // if client_result_error locked synchronously on Tokio, this would deadlock.
    tokio::task::yield_now().await;
    let _ = release_tx.send(());
    holder.join().unwrap();
    let masked = tokio::time::timeout(std::time::Duration::from_secs(2), task)
        .await
        .expect("client_result_error must complete once writer lock drops")
        .unwrap();
    assert!(matches!(
        masked,
        CoreError::MaskedUpstream { status: 502, .. }
    ));
}

#[tokio::test(flavor = "current_thread")]
async fn non_zai_quota_exhausted_error_is_still_masked_by_sanitize_errors() {
    let conn = openproxy_db::test_db::open_in_memory();
    conn.execute(
        "INSERT OR REPLACE INTO providers(id, name, base_url, format, auth_type, sanitize_errors) \
         VALUES ('openai', 'OpenAI', 'https://api.openai.com', 'openai', 'bearer', 1)",
        [],
    )
    .unwrap();
    let shared = Arc::new(parking_lot::Mutex::new(conn));
    let err = CoreError::upstream_error_classified(
        429,
        "openai",
        "gpt-4o",
        r#"{"error":{"code":"quota_exhausted","message":"internal billing detail"}}"#,
        false,
        openproxy_types::UpstreamErrorClass::Generic,
    );
    let masked = client_result_error(
        shared,
        openproxy_types::ids::ComboId(1),
        &openproxy_types::ids::ProviderId::new("openai"),
        &err,
        false,
    )
    .await;
    assert!(
        matches!(masked, CoreError::MaskedUpstream { status: 429, .. }),
        "non-zai quota_exhausted must still be masked, got: {masked:?}"
    );
}

#[test]
fn zdr_with_recording_strips_payloads_and_sanitizes_errors_while_preserving_analytics() {
    let tracker = make_test_tracker();
    tracker.set_recording(true);
    let (combo, mut target) = make_test_combo_and_target();
    target.account_id = Some(openproxy_types::ids::AccountId(42));
    let model = openproxy_types::models::Model {
        row_id: openproxy_types::ids::ModelRowId(7),
        provider_id: openproxy_types::ids::ProviderId::new("test"),
        model_id: openproxy_types::ids::ModelId::new("gpt-4o-zdr"),
        ..Default::default()
    };

    let (_tx, rx) = tokio::sync::watch::channel(None);
    let mut req = test_pipeline_request(
        "gpt-4o-zdr",
        vec![openproxy_types::OpenAIMessage {
            role: "user".into(),
            content: Some(serde_json::Value::String("TOP SECRET PROMPT".into())),
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extra: serde_json::Map::new(),
        }],
        rx,
    );
    req.zdr = true;
    req.api_key_id = Some(openproxy_types::ids::ApiKeyId(99));
    req.request_body_json = Some(bytes::Bytes::from_static(br#"{"secret":"prompt"}"#));
    let mut req_headers = std::collections::BTreeMap::new();
    req_headers.insert("x-session-id".to_string(), "sess-secret-123".to_string());
    req.request_headers = Arc::new(req_headers.clone());

    let mut resp_headers = std::collections::BTreeMap::new();
    resp_headers.insert("x-request-id".to_string(), "upstream-req-1".to_string());

    let raw_err = CoreError::upstream_error(
        400,
        "test",
        "gpt-4o-zdr",
        "Upstream reflected TOP SECRET PROMPT in error body",
        false,
    );

    let mut builder = UsageRecordBuilder::new(&tracker, req, &combo, &target)
        .model_opt(Some(&model))
        .err(&raw_err)
        .connect_ms_opt(Some(12))
        .ttft_ms_opt(Some(34))
        .total_ms(120)
        .status_code(400)
        .prompt_tokens_opt(Some(111))
        .completion_tokens_opt(Some(222))
        .cached_tokens(Some(33))
        .response_body_json(Some(
            serde_json::json!({"choices": [{"message": {"content": "SECRET RESPONSE"}}]}),
        ))
        .request_headers(Some(req_headers))
        .response_headers(Some(resp_headers))
        .is_streaming(true)
        .stream_complete(false)
        .client_response(true);

    let input = builder.build_usage_input(Some(111), false, Some(222), false, None, None);

    // ZDR guarantees: zero payloads, zero headers, zero session hash, sanitized errors.
    assert!(input.request_body_json.is_none());
    assert!(input.response_body_json.is_none());
    assert!(input.request_headers.is_none());
    assert!(input.response_headers.is_none());
    assert!(input.session_hash.is_none());
    assert_eq!(input.error_msg.as_deref(), Some("zdr:upstream_http_400"));
    assert_eq!(
        input.error_message.as_deref(),
        Some("zdr:upstream_http_400")
    );
    assert!(
        !input
            .error_msg
            .as_deref()
            .unwrap_or_default()
            .contains("TOP SECRET")
    );

    // Analytics metadata remains intact.
    assert_eq!(input.prompt_tokens, Some(111));
    assert_eq!(input.completion_tokens, Some(222));
    assert_eq!(input.cached_tokens, Some(33));
    assert_eq!(input.connect_ms, Some(12));
    assert_eq!(input.ttft_ms, Some(34));
    assert_eq!(input.total_ms, 120);
    assert_eq!(input.status_code, 400);
    assert_eq!(input.api_key_id, Some(openproxy_types::ids::ApiKeyId(99)));
    assert_eq!(input.provider_id, target.provider_id);
    assert_eq!(input.account_id, Some(openproxy_types::ids::AccountId(42)));
    assert_eq!(input.combo_id, Some(combo.id));
    assert_eq!(input.upstream_model_id, "gpt-4o-zdr");
    assert_ne!(
        input.flags & openproxy_types::usage::USAGE_FLAG_IS_STREAMING,
        0
    );
    assert_ne!(
        input.flags & openproxy_types::usage::USAGE_FLAG_CLIENT_RESPONSE,
        0
    );
}

#[test]
fn zdr_usage_record_builder_does_not_clone_and_zeroizes_on_drop() {
    assert!(std::mem::needs_drop::<UsageRecordBuilder<'_>>());

    let tracker = make_test_tracker();
    tracker.set_recording(true);
    let (combo, target) = make_test_combo_and_target();

    let (_tx, rx) = tokio::sync::watch::channel(None);
    let mut req = test_pipeline_request("gpt-4o-zdr", vec![], rx);
    req.zdr = true;
    req.endpoint_kind = openproxy_types::endpoint::EndpointKind::SystemOne;
    req.request_body_json = Some(bytes::Bytes::from_static(br#"{"secret":"body"}"#));

    let mut req_headers = std::collections::BTreeMap::new();
    req_headers.insert("authorization".to_string(), "Bearer sk-secret".to_string());
    let mut resp_headers = std::collections::BTreeMap::new();
    resp_headers.insert("set-cookie".to_string(), "sid=secret".to_string());

    let mut builder = UsageRecordBuilder::new(&tracker, req, &combo, &target)
        .response_body_json(Some(serde_json::json!({"text": "SECRET OUTPUT"})))
        .request_headers(Some(req_headers))
        .response_headers(Some(resp_headers));

    let input = builder.build_usage_input(Some(10), false, Some(20), false, None, None);
    assert!(input.request_body_json.is_none());
    assert!(input.response_body_json.is_none());
    assert!(input.request_headers.is_none());
    assert!(input.response_headers.is_none());
    assert_eq!(
        input.endpoint_kind,
        openproxy_types::endpoint::EndpointKind::SystemOne
    );

    // Remaining sensitive buffers on the builder are zeroized when dropped.
    drop(builder);
}

#[path = "usage_tracker_tests_extra.rs"]
mod extra;
