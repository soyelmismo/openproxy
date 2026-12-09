use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_high_concurrency_compression_stats_isolation() {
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

    let num_requests = 100;
    let mut tasks = Vec::new();
    let mut reqs = Vec::new();

    for i in 0..num_requests {
        let is_compressible = i % 2 == 0;
        let content = if is_compressible {
            // This fixture removes separate whitespace tokens. A trailing
            // newline can merge with spaces in BPE and save chars but no tokens.
            "hello   world   this   is   a   test   ".repeat(50)
        } else {
            "short text".to_string()
        };

        let (_tx, rx) = tokio::sync::watch::channel(None);
        let req = PipelineRequest {
            request_id: RequestId::new(),
            trace_id: TraceId::new(),
            combo_id: ComboId(1),
            openai_request: Arc::new(OpenAIRequest {
                model: format!("model-{i}"),
                messages: vec![openproxy_types::OpenAIMessage {
                    role: "user".into(),
                    content: Some(serde_json::Value::String(content)),
                    name: None,
                    tool_calls: None,
                    tool_call_id: None,
                    extra: serde_json::Map::new(),
                }],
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
            client_disconnected: rx,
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
        };

        let ctx = crate::context::PipelineContext::new(req.clone(), pipeline.clone());
        reqs.push((is_compressible, req));

        tasks.push(tokio::spawn(async move {
            crate::stages::target::prefix::prepare_messages_for_formatting(&ctx);
        }));
    }

    for t in tasks {
        t.await.unwrap();
    }

    for (i, (is_compressible, req)) in reqs.iter().enumerate() {
        let guard = req.compression_stats.lock();
        assert!(guard.is_some(), "request {i} must have stats recorded");
        let stats = guard.as_ref().unwrap();
        if *is_compressible {
            assert!(
                stats.savings_pct_opt().is_some_and(|p| p > 0.0),
                "req {i} (compressible) must have positive savings"
            );
            assert!(
                stats.techniques_csv().is_some(),
                "req {i} (compressible) must have techniques"
            );
        } else {
            assert_eq!(
                stats.savings_pct_opt(),
                None,
                "req {i} (uncompressible) must have NO savings"
            );
            assert_eq!(
                stats.techniques_csv(),
                None,
                "req {i} (uncompressible) must have NO techniques"
            );
        }
    }
}

#[tokio::test]
async fn test_compression_stats_empty_requests() {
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
    let (_tx, rx) = tokio::sync::watch::channel(None);
    let req = test_pipeline_request("test-model", vec![], rx);

    let ctx = crate::context::PipelineContext::new(req.clone(), pipeline);
    let prepared = crate::stages::target::prefix::prepare_messages_for_formatting(&ctx);
    assert!(prepared.is_empty(), "prepared messages must be empty");

    let guard = req.compression_stats.lock();
    assert!(
        guard.is_some(),
        "empty request must initialize CompressionStats::empty"
    );
    let stats = guard.as_ref().unwrap();
    assert_eq!(stats.savings_pct_opt(), None);
    assert_eq!(stats.techniques_csv(), None);
}

#[tokio::test]
async fn test_compression_stats_failed_requests_and_cloned_retries() {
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
    let (combo, target) = make_test_combo_and_target();
    let mut tracker = make_test_tracker();
    let (background_tx, mut background_rx) = tokio::sync::mpsc::channel(2);
    tracker.background_tx = background_tx;

    let (_tx, rx) = tokio::sync::watch::channel(None);
    let compressible_content = "hello   world   this   is   a   test   ".repeat(50);
    let req = test_pipeline_request(
        "test-model",
        vec![openproxy_types::OpenAIMessage {
            role: "user".into(),
            content: Some(serde_json::Value::String(compressible_content)),
            name: None,
            tool_calls: None,
            tool_call_id: None,
            extra: serde_json::Map::new(),
        }],
        rx,
    );

    // Attempt 1: Prepares messages, encounters failure
    let ctx1 = crate::context::PipelineContext::new(req.clone(), pipeline.clone());
    let _ = crate::stages::target::prefix::prepare_messages_for_formatting(&ctx1);
    {
        let guard = req.compression_stats.lock();
        assert!(guard.is_some(), "attempt 1 must populate compression_stats");
        assert!(guard.as_ref().unwrap().savings_pct_opt().is_some());
    }

    // Record failure on Attempt 1
    let err = CoreError::UpstreamTimeout {
        phase: "connect".to_string(),
        ms: 100,
    };
    let mut builder1 = UsageRecordBuilder::new(&tracker, req.clone(), &combo, &target);
    builder1 = builder1.err(&err);
    let res1 = builder1.record().await;
    assert!(res1.is_ok(), "recording failure must succeed");

    // Attempt 2 (Retry on next target with cloned request)
    let cloned_req = req;
    let ctx2 = crate::context::PipelineContext::new(cloned_req.clone(), pipeline);
    let _ = crate::stages::target::prefix::prepare_messages_for_formatting(&ctx2);

    // Verify stats were preserved across retry without re-allocating or zeroing
    {
        let stats_lock = Arc::clone(&cloned_req.compression_stats);
        let guard2 = stats_lock.lock();
        assert!(
            guard2.is_some(),
            "cloned request retains compression stats across retries"
        );
        assert!(
            guard2.as_ref().unwrap().savings_pct_opt().is_some(),
            "savings pct must remain positive on retry"
        );
    }

    // Record success on Attempt 2
    let mut target2 = target.clone();
    target2.id = openproxy_types::ids::ComboTargetId(2);
    let mut builder2 = UsageRecordBuilder::new(&tracker, cloned_req, &combo, &target2);
    builder2.prompt_tokens = Some(50);
    builder2.completion_tokens = Some(10);
    let res2 = builder2.record().await;
    assert!(res2.is_ok(), "recording success on retry must succeed");
    assert!(background_rx.try_recv().is_ok());
    assert!(background_rx.try_recv().is_ok());
}

#[tokio::test]
async fn recording_waits_for_capacity_and_preserves_order() {
    let mut tracker = make_test_tracker();
    let (sender, mut receiver) = tokio::sync::mpsc::channel(1);
    tracker.background_tx = sender;
    let (combo, target) = make_test_combo_and_target();
    let tuple = make_test_builder(&tracker, &combo, &target)
        .record()
        .await
        .unwrap()
        .unwrap();
    let mark = tracker.mark_client_response(Some(tuple));
    tokio::pin!(mark);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(20), &mut mark)
            .await
            .is_err()
    );
    assert!(matches!(
        receiver.recv().await,
        Some(crate::worker::BackgroundJob::JournalWake)
    ));
    mark.await;
    assert!(matches!(
        receiver.recv().await,
        Some(crate::worker::BackgroundJob::JournalWake)
    ));
    let jobs = pending_jobs(&tracker).await;
    assert_eq!(jobs.len(), 2);
    assert!(matches!(
        jobs.first(),
        Some(crate::worker::BackgroundJob::RecordAttempt { .. })
    ));
    assert!(matches!(
        jobs.get(1),
        Some(crate::worker::BackgroundJob::MarkClientResponse { .. })
    ));
}

#[tokio::test]
async fn closed_usage_worker_is_reported_to_the_builder() {
    let tracker = make_test_tracker();
    let (combo, target) = make_test_combo_and_target();
    assert!(
        make_test_builder(&tracker, &combo, &target)
            .record()
            .await
            .is_err()
    );
}

#[tokio::test]
async fn selection_reputation_is_updated_once_per_attempt() {
    let mut tracker = make_test_tracker();
    let (sender, mut receiver) = tokio::sync::mpsc::channel(1);
    tracker.background_tx = sender;
    let (combo, target) = make_test_combo_and_target();
    make_test_builder(&tracker, &combo, &target)
        .record()
        .await
        .unwrap();
    let job = receiver.recv().await.unwrap();
    assert!(matches!(job, crate::worker::BackgroundJob::JournalWake));
    let conn = Arc::clone(&tracker.conn);
    tokio::task::spawn_blocking(move || crate::worker::process_job(&conn, job))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        tracker
            .selection_registry
            .target_metrics(target.id)
            .success_count,
        1
    );
}

#[tokio::test]
async fn usage_worker_drains_accepted_jobs_and_marks_winner() {
    let mut tracker = make_test_tracker();
    let conn = Arc::clone(&tracker.conn);
    let (sender, receiver) = tokio::sync::mpsc::channel(4);
    let worker = crate::worker::spawn_worker(Arc::clone(&conn), receiver);
    tracker.background_tx = sender;
    let (combo, target) = make_test_combo_and_target();
    let tuple = make_test_builder(&tracker, &combo, &target)
        .record()
        .await
        .unwrap();
    tracker.mark_client_response(tuple).await;
    for _ in 0..96 {
        make_test_builder(&tracker, &combo, &target)
            .record()
            .await
            .unwrap();
    }
    worker.shutdown().await.unwrap();
    assert!(tracker.background_tx.is_closed());
    let (count, winners): (i64, i64) = tokio::task::spawn_blocking(move || {
        conn.lock()
            .query_row(
                "SELECT count(*), sum(client_response) FROM usage",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap()
    })
    .await
    .unwrap();
    assert_eq!((count, winners), (97, 1));
    assert!(pending_jobs(&tracker).await.is_empty());
    worker.shutdown().await.unwrap();
}

#[tokio::test]
async fn usage_worker_surfaces_persistence_failures_at_shutdown() {
    let mut tracker = make_test_tracker();
    let conn = Arc::clone(&tracker.conn);
    tokio::task::spawn_blocking(move || {
        conn.lock()
            .execute_batch(
                "CREATE TRIGGER reject_usage BEFORE INSERT ON usage
             BEGIN SELECT RAISE(FAIL, 'usage persistence rejected'); END;",
            )
            .unwrap();
    })
    .await
    .unwrap();
    let (sender, receiver) = tokio::sync::mpsc::channel(1);
    let worker = crate::worker::spawn_worker(Arc::clone(&tracker.conn), receiver);
    tracker.background_tx = sender;
    let (combo, target) = make_test_combo_and_target();
    make_test_builder(&tracker, &combo, &target)
        .record()
        .await
        .unwrap();
    assert!(worker.shutdown().await.is_err());
    assert_eq!(pending_jobs(&tracker).await.len(), 1);
}

#[test]
fn estimate_completion_tokens_from_bytes_handles_zero_uncapped_and_capped() {
    assert_eq!(estimate_completion_tokens_from_bytes(0, None), None);
    assert_eq!(estimate_completion_tokens_from_bytes(0, Some(100)), None);
    assert_eq!(estimate_completion_tokens_from_bytes(1, None), Some(1));
    assert_eq!(estimate_completion_tokens_from_bytes(4, None), Some(1));
    assert_eq!(estimate_completion_tokens_from_bytes(5, None), Some(2));
    assert_eq!(estimate_completion_tokens_from_bytes(400, None), Some(100));
    assert_eq!(
        estimate_completion_tokens_from_bytes(400, Some(64)),
        Some(64)
    );
    assert_eq!(
        estimate_completion_tokens_from_bytes(400, Some(0)),
        Some(100)
    );
}

#[test]
fn compute_completion_tokens_falls_back_to_delivered_bytes_under_zdr() {
    let tracker = make_test_tracker();
    let (combo, target) = make_test_combo_and_target();

    // ZDR without response_body_json: delivered_bytes == 0 -> (None, false)
    let (_tx0, rx0) = tokio::sync::watch::channel(None);
    let mut req0 = test_pipeline_request("gpt-4o", vec![], rx0);
    req0.zdr = true;
    let b0 = UsageRecordBuilder::new(&tracker, req0, &combo, &target).delivered_response_bytes(0);
    assert_eq!(b0.compute_completion_tokens(), (None, false));

    // ZDR without response_body_json: delivered_bytes > 0 uncapped
    let (_tx1, rx1) = tokio::sync::watch::channel(None);
    let mut req1 = test_pipeline_request("gpt-4o", vec![], rx1);
    req1.zdr = true;
    let b1 = UsageRecordBuilder::new(&tracker, req1, &combo, &target).delivered_response_bytes(200);
    assert_eq!(b1.compute_completion_tokens(), (Some(50), true));

    // Capped by max_tokens
    let (_tx2, rx2) = tokio::sync::watch::channel(None);
    let mut req2 = test_pipeline_request("gpt-4o", vec![], rx2);
    req2.zdr = true;
    std::sync::Arc::make_mut(&mut req2.openai_request).max_tokens = Some(25);
    let b2 = UsageRecordBuilder::new(&tracker, req2, &combo, &target).delivered_response_bytes(200);
    assert_eq!(b2.compute_completion_tokens(), (Some(25), true));

    // Capped by max_completion_tokens (takes precedence over max_tokens)
    let (_tx3, rx3) = tokio::sync::watch::channel(None);
    let mut req3 = test_pipeline_request("gpt-4o", vec![], rx3);
    req3.zdr = true;
    {
        let inner = std::sync::Arc::make_mut(&mut req3.openai_request);
        inner.max_tokens = Some(40);
        inner
            .extra
            .insert("max_completion_tokens".to_string(), serde_json::json!(15));
    }
    let b3 = UsageRecordBuilder::new(&tracker, req3, &combo, &target).delivered_response_bytes(200);
    assert_eq!(b3.compute_completion_tokens(), (Some(15), true));

    // Explicit Some(0) from upstream always takes priority over delivered_response_bytes
    let (_tx4, rx4) = tokio::sync::watch::channel(None);
    let mut req4 = test_pipeline_request("gpt-4o", vec![], rx4);
    req4.zdr = true;
    let b4 = UsageRecordBuilder::new(&tracker, req4, &combo, &target)
        .completion_tokens_opt(Some(0))
        .delivered_response_bytes(400);
    assert_eq!(b4.compute_completion_tokens(), (Some(0), false));
}

#[tokio::test]
async fn streaming_state_discard_sink_never_counts_delivered_completion_chars() {
    let mut state = crate::streaming_state::StreamingState::new_with_zdr(false, true);
    let payload = r#"{"id":"chatcmpl-discard","object":"chat.completion.chunk","created":1700000000,"model":"gpt-4o","choices":[{"index":0,"delta":{"content":"hello world from discard"},"finish_reason":null}]}"#;
    state.light_counter.record_chunk(payload, true);
    let sse_frame = bytes::Bytes::from(format!("data: {payload}\n\n"));

    state
        .send_gated(&crate::race_sink::StreamSink::Discard, sse_frame)
        .await
        .unwrap();

    assert_eq!(state.delivered_to_client_bytes, 0);
    assert_eq!(state.delivered_completion_chars(), 0);
}

#[tokio::test]
async fn streaming_state_zdr_estimates_from_content_chars_not_sse_framing() {
    let (tx, mut rx) = tokio::sync::mpsc::channel(4);
    let sink = crate::race_sink::StreamSink::direct(tx);
    let mut state = crate::streaming_state::StreamingState::new_with_zdr(false, true);

    // Large SSE JSON envelope (~190 bytes), but only 2 bytes of actual content ("hi").
    let payload = r#"{"id":"chatcmpl-1234567890abcdef","object":"chat.completion.chunk","created":1700000000,"model":"gpt-4o-2024-08-06","choices":[{"index":0,"delta":{"content":"hi"},"finish_reason":null}]}"#;
    state.light_counter.record_chunk(payload, true);
    let sse_frame = bytes::Bytes::from(format!("data: {payload}\n\n"));
    assert!(sse_frame.len() > 150);

    state.send_gated(&sink, sse_frame).await.unwrap();
    let _received = rx.recv().await.unwrap();

    assert_eq!(state.delivered_completion_chars(), 2);

    let tracker = make_test_tracker();
    let (combo, target) = make_test_combo_and_target();
    let (_dtx, drx) = tokio::sync::watch::channel(None);
    let mut req = test_pipeline_request("gpt-4o", vec![], drx);
    req.zdr = true;
    let builder = UsageRecordBuilder::new(&tracker, req, &combo, &target)
        .delivered_response_bytes(state.delivered_completion_chars());

    // 2 content chars -> ceil(2/4) = 1 token (not ~48 tokens from raw SSE framing).
    assert_eq!(builder.compute_completion_tokens(), (Some(1), true));
}
