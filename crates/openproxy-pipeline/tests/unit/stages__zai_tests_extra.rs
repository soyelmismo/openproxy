use super::*;

async fn spawn_mock(response: &'static str) -> (String, tokio::task::JoinHandle<String>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock listener");
    let addr = listener.local_addr().expect("mock addr");
    let base = format!("http://127.0.0.1:{}", addr.port());
    let handle = tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (mut socket, _) = listener.accept().await.expect("accept");
        let mut buf = vec![0u8; 8192];
        let n = socket.read(&mut buf).await.unwrap_or(0);
        let request = String::from_utf8_lossy(&buf[..n]).to_string();
        let _ = socket.write_all(response.as_bytes()).await;
        let _ = socket.flush().await;
        let _ = socket.shutdown().await;
        request
    });
    (base, handle)
}

#[tokio::test(flavor = "multi_thread")]
async fn full_pipeline_paid_dispatch_uses_selected_credential_and_local_route() {
    let body = serde_json::json!({
        "id":"msg_pipeline", "type":"message", "role":"assistant", "model":STARTER_MODEL,
        "content":[{"type":"text","text":"pipeline ok"}], "stop_reason":"end_turn",
        "usage":{"input_tokens":2,"output_tokens":3}
    })
    .to_string();
    let response = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut wire = Vec::new();
        loop {
            let mut chunk = [0; 4096];
            let n = socket.read(&mut chunk).await.unwrap();
            assert!(n > 0, "request ended early");
            wire.extend_from_slice(&chunk[..n]);
            if let Some(end) = wire.windows(4).position(|v| v == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&wire[..end]);
                let length = head
                    .lines()
                    .find_map(|line| {
                        let (key, value) = line.split_once(':')?;
                        key.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().unwrap())
                    })
                    .unwrap_or(0);
                if wire.len() >= end + 4 + length {
                    break;
                }
            }
        }
        socket.write_all(response.as_bytes()).await.unwrap();
        String::from_utf8(wire).unwrap()
    });
    let pools = vec![
        starter_pool(QuotaPoolStatus::Absent, &[]),
        paid_pool(QuotaPoolStatus::Active),
    ];
    let (mut pipeline, account_id) = pipeline_with_zai_account("pipeline-wire", pools);
    pipeline.config.adapters = Arc::new(vec![
        openproxy_adapters::adapters::ProviderAdapterEnum::Zai(Box::new(
            openproxy_adapters::adapters::zai::ZaiAdapter::with_base_url(&base),
        )),
    ]);
    let mut target = resolved_target(account_id, STARTER_MODEL);
    target.model.capabilities_json =
        Some(serde_json::json!({"streaming":false}).to_string().into());
    let (mut request, _disconnect_guard) = crate::test_utils::make_request(ComboId(1));
    request.api_key_id = Some(crate::test_utils::seed_test_api_key(&pipeline.conn.lock()));
    request.stream_sink = None;
    let result = pipeline.execute_test_target(request, target).await;
    assert_eq!(
        result.status_code, 200,
        "pipeline error: {:?}",
        result.error
    );
    assert!(result.error.is_none());
    let wire = tokio::time::timeout(std::time::Duration::from_secs(5), server)
        .await
        .unwrap()
        .unwrap();
    assert!(wire.starts_with("POST /v1/messages "));
    assert!(wire.contains(&format!("Bearer {API_KEY_SENTINEL}")));
    assert!(!wire.contains(JWT_SENTINEL));
    assert!(wire.contains("anthropic-version"));
    assert!(wire.contains(STARTER_MODEL));
}

#[tokio::test]
async fn autoclaw_preparation_routes_full_model_with_its_own_credential() {
    let model = "GLM-5.3";
    let mut wallet = starter_pool(QuotaPoolStatus::Active, &[model]);
    wallet.source = QuotaSource::AutoclawStarter;
    let (pipeline, account_id) = pipeline_with_zai_account(
        "autoclaw-full",
        vec![wallet, paid_pool(QuotaPoolStatus::Active)],
    );
    let target = resolved_target(account_id, model);
    let prepared = prepare_zai_route(&pipeline, &target, "https://paid.invalid", None)
        .await
        .unwrap();
    assert_eq!(prepared.route.source, QuotaSource::AutoclawStarter);
    assert_eq!(prepared.route.format, openproxy_types::TargetFormat::Openai);
    assert_eq!(
        prepared.route.url,
        "https://autoglm-api.autoglm.ai/autoclaw-proxy/proxy/autoclaw/chat/completions"
    );
    let mut headers = vec![("Authorization".into(), format!("Bearer {API_KEY_SENTINEL}"))];
    let body = prepared
        .route
        .finalize(
            bytes::Bytes::from_static(br#"{"model":"GLM-5.3"}"#),
            &mut headers,
        )
        .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(body["model"], "zaicoding_glm-5.3");
    assert!(
        headers
            .iter()
            .any(|(name, value)| name.eq_ignore_ascii_case("x-request-model")
                && value == "zaicoding_glm-5.3")
    );
    assert!(
        headers
            .iter()
            .any(|(name, value)| name.eq_ignore_ascii_case("x-authorization")
                && value == &format!("Bearer {AUTOCLAW_SENTINEL}"))
    );
    assert!(
        !headers
            .iter()
            .any(|(_, value)| value.contains(API_KEY_SENTINEL) || value.contains(JWT_SENTINEL))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn unary_dispatch_sends_paid_api_key_header_and_reads_json_response() {
    let response = "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 89\r\nconnection: close\r\n\r\n\
        {\"id\":\"msg_1\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[{\"type\":\"text\",\"text\":\"ok\"}]}";
    let (base, handle) = spawn_mock(response).await;

    let pools = vec![
        starter_pool(QuotaPoolStatus::Absent, &[STARTER_MODEL]),
        paid_pool(QuotaPoolStatus::Active),
    ];
    let (pipeline, account_id) = pipeline_with_zai_account("e2e-unary", pools);
    let target = resolved_target(account_id, STARTER_MODEL);

    let prepared = prepare_zai_route(&pipeline, &target, &base, None)
        .await
        .expect("paid route prepared");
    assert_eq!(prepared.route.source, QuotaSource::CodingPlan);
    assert_eq!(prepared.route.url, format!("{base}/v1/messages"));

    // Dispatch the prepared route against the mocked upstream using the same
    // adapter header builder the pipeline uses, then assert on the wire.
    let adapter = openproxy_adapters::adapters::zai::ZaiAdapter::with_base_url(&base);
    let headers = adapter.build_headers(
        &prepared.route.credential,
        openproxy_types::TargetFormat::Anthropic,
        &ModelId::new(STARTER_MODEL),
    );
    let client = openproxy_adapters::upstream::UpstreamClient::new();
    let mut request = openproxy_adapters::upstream::UpstreamRequest::post_json(
        prepared.route.url.clone(),
        bytes::Bytes::from_static(b"{\"model\":\"glm-5.3-flash\"}"),
    );
    request.is_streaming = false;
    for (k, v) in &headers {
        request.headers.insert(
            http::HeaderName::from_bytes(k.as_bytes()).expect("header name"),
            http::HeaderValue::from_str(v).expect("header value"),
        );
    }
    let resp = client
        .call(
            request,
            openproxy_adapters::upstream::TimeoutProfile::Chat,
            openproxy_adapters::upstream::CancellationToken::new(),
        )
        .await
        .expect("mock call");
    assert_eq!(resp.status, http::StatusCode::OK);
    let body = resp.collect().await.expect("collect body");
    assert!(
        String::from_utf8_lossy(&body).contains("\"msg_1\""),
        "unary JSON body must round-trip from the mock"
    );

    let captured = handle.await.expect("mock join");
    assert!(
        captured.contains(&format!("Bearer {API_KEY_SENTINEL}")),
        "paid dispatch must authenticate with the Coding Plan API key; request was: {captured}"
    );
    assert!(
        !captured.contains(JWT_SENTINEL),
        "paid dispatch must not send the ZCode JWT"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn streaming_dispatch_sends_paid_key_and_reads_sse_frames() {
    let response = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n\
        event: message_start\n\
        data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_2\"}}\n\n\
        event: content_block_delta\n\
        data: {\"type\":\"content_block_delta\",\"delta\":{\"type\":\"text_delta\",\"text\":\"hi\"}}\n\n\
        event: message_stop\n\
        data: {\"type\":\"message_stop\"}\n\n";
    let (base, handle) = spawn_mock(response).await;

    let pools = vec![
        starter_pool(QuotaPoolStatus::Absent, &[STARTER_MODEL]),
        paid_pool(QuotaPoolStatus::Active),
    ];
    let (pipeline, account_id) = pipeline_with_zai_account("e2e-stream", pools);
    let target = resolved_target(account_id, STARTER_MODEL);

    let prepared = prepare_zai_route(&pipeline, &target, &base, None)
        .await
        .expect("paid route prepared");

    let adapter = openproxy_adapters::adapters::zai::ZaiAdapter::with_base_url(&base);
    let headers = adapter.build_headers(
        &prepared.route.credential,
        openproxy_types::TargetFormat::Anthropic,
        &ModelId::new(STARTER_MODEL),
    );
    let client = openproxy_adapters::upstream::UpstreamClient::new();
    let mut request = openproxy_adapters::upstream::UpstreamRequest::post_json(
        prepared.route.url.clone(),
        bytes::Bytes::from_static(b"{\"model\":\"glm-5.3-flash\",\"stream\":true}"),
    );
    request.is_streaming = true;
    for (k, v) in &headers {
        request.headers.insert(
            http::HeaderName::from_bytes(k.as_bytes()).expect("header name"),
            http::HeaderValue::from_str(v).expect("header value"),
        );
    }
    let resp = client
        .call(
            request,
            openproxy_adapters::upstream::TimeoutProfile::Chat,
            openproxy_adapters::upstream::CancellationToken::new(),
        )
        .await
        .expect("mock call");
    let body = resp.collect().await.expect("collect streaming body");
    let text = String::from_utf8_lossy(&body);
    assert!(text.contains("message_start"), "stream must carry frames");
    assert!(text.contains("message_stop"), "stream must terminate");

    let captured = handle.await.expect("mock join");
    assert!(
        captured.contains(&format!("Bearer {API_KEY_SENTINEL}")),
        "streaming paid dispatch must authenticate with the Coding Plan API key"
    );
    assert!(!captured.contains(JWT_SENTINEL));
}

#[tokio::test(flavor = "multi_thread")]
async fn dispatch_stage_zai_starter_depletion_falls_back_to_paid_with_cloaking() {
    let depleted_body = r#"{"error":{"code":"quota_exhausted","message":"starter depleted"}}"#;
    let depleted_resp: &'static str = Box::leak(
        format!(
            "HTTP/1.1 403 Forbidden\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{depleted_body}",
            depleted_body.len()
        )
        .into_boxed_str(),
    );
    let ok_body = serde_json::json!({
        "id": "msg_paid_fb", "type": "message", "role": "assistant", "model": STARTER_MODEL,
        "content": [{"type": "text", "text": "paid fallback ok"}], "stop_reason": "end_turn",
        "usage": {"input_tokens": 3, "output_tokens": 4}
    })
    .to_string();
    let ok_resp: &'static str = Box::leak(
        format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{ok_body}",
            ok_body.len()
        )
        .into_boxed_str(),
    );
    let (starter_base, starter_handle) = spawn_mock(depleted_resp).await;
    let (paid_base, paid_handle) = spawn_mock(ok_resp).await;

    let pools = vec![
        starter_pool(QuotaPoolStatus::Active, &[STARTER_MODEL]),
        paid_pool(QuotaPoolStatus::Active),
    ];
    let (mut pipeline, account_id) = pipeline_with_zai_account("dispatch-fb-cloak", pools);
    pipeline.config.adapters = Arc::new(vec![
        openproxy_adapters::adapters::ProviderAdapterEnum::Zai(Box::new(
            openproxy_adapters::adapters::zai::ZaiAdapter::with_base_url(&paid_base),
        )),
    ]);

    let mut target = resolved_target(account_id, STARTER_MODEL);
    target.target.client_profile = Some(openproxy_types::ClientProfile::ClaudeCode);

    let mut prepared: ZaiPreparedRoute = prepare_zai_route(&pipeline, &target, &paid_base, None)
        .await
        .expect("starter route prepared");
    assert_eq!(prepared.route.source, QuotaSource::ZcodeStarter);
    prepared.route.url = format!("{starter_base}/v1/messages");

    let (mut req, _disconnect) = crate::test_utils::make_request(ComboId(1));
    req.api_key_id = Some(crate::test_utils::seed_test_api_key(&pipeline.conn.lock()));
    req.stream_sink = None;

    let combo = openproxy_types::combos::Combo {
        id: ComboId(1),
        name: "zai-fb".into(),
        strategy: openproxy_types::combos::Strategy::Priority,
        race_size: 1,
        ..Default::default()
    };
    let mut ctx = crate::context::PipelineContext::new(req, pipeline);
    ctx.combo = Some(combo);
    ctx.current_target = Some(target);
    ctx.target_format = Some(openproxy_types::TargetFormat::Anthropic);
    ctx.is_streaming = Some(false);
    ctx.resolved_timeouts = Some(ctx.pipeline.config.defaults);
    ctx.body_bytes = Some(bytes::Bytes::from(
        serde_json::json!({
            "model": STARTER_MODEL,
            "max_tokens": 64,
            "system": [{
                "type": "text",
                "text": "x-anthropic-billing-header: cc_version=2.1.100; cc_entrypoint=cli; cch=00000;"
            }],
            "messages": [{"role": "user", "content": "hi"}]
        })
        .to_string(),
    ));
    ctx.zai_route = Some(prepared);

    let chain = crate::pipeline_chain![crate::stages::target::DispatchStage];
    let res = chain.execute(ctx).await.expect("dispatch stage result");
    assert_eq!(res.status_code, 200, "fallback failed: {:?}", res.error);
    assert!(res.error.is_none());

    let starter_wire = tokio::time::timeout(std::time::Duration::from_secs(5), starter_handle)
        .await
        .unwrap()
        .unwrap();
    assert!(
        starter_wire.contains(JWT_SENTINEL),
        "starter attempt must use starter JWT"
    );

    let paid_wire = tokio::time::timeout(std::time::Duration::from_secs(5), paid_handle)
        .await
        .unwrap()
        .unwrap();
    assert!(
        paid_wire.contains(&format!("Bearer {API_KEY_SENTINEL}")),
        "paid fallback must authenticate with paid API key, got: {paid_wire}"
    );
    assert!(!paid_wire.contains(JWT_SENTINEL));
    assert!(
        paid_wire.to_ascii_lowercase().contains("x-app: cli"),
        "paid fallback must apply ClaudeCode profile cloaking headers, got: {paid_wire}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn dispatch_stage_masks_unrecovered_zai_depletion_when_sanitize_errors_enabled() {
    let depleted_body = r#"{"error":{"code":"quota_exhausted","message":"secret zai quota msg"}}"#;
    let depleted_resp: &'static str = Box::leak(
        format!(
            "HTTP/1.1 403 Forbidden\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{depleted_body}",
            depleted_body.len()
        )
        .into_boxed_str(),
    );
    let (starter_base, starter_handle) = spawn_mock(depleted_resp).await;

    // Only starter pool active (no paid pool), so fallback cannot recover.
    let pools = vec![
        starter_pool(QuotaPoolStatus::Active, &[STARTER_MODEL]),
        paid_pool(QuotaPoolStatus::Absent),
    ];
    let (mut pipeline, account_id) = pipeline_with_zai_account("dispatch-mask-unrec", pools);
    pipeline
        .conn
        .lock()
        .execute(
            "UPDATE providers SET sanitize_errors = 1 WHERE id = 'zai'",
            [],
        )
        .unwrap();
    pipeline.config.adapters = Arc::new(vec![
        openproxy_adapters::adapters::ProviderAdapterEnum::Zai(Box::new(
            openproxy_adapters::adapters::zai::ZaiAdapter::with_base_url(&starter_base),
        )),
    ]);

    let target = resolved_target(account_id, STARTER_MODEL);
    let mut prepared: ZaiPreparedRoute = prepare_zai_route(&pipeline, &target, &starter_base, None)
        .await
        .expect("starter route prepared");
    prepared.route.url = format!("{starter_base}/v1/messages");

    let (mut req, _disconnect) = crate::test_utils::make_request(ComboId(-1));
    req.api_key_id = Some(crate::test_utils::seed_test_api_key(&pipeline.conn.lock()));
    req.stream_sink = None;

    let combo = openproxy_types::combos::Combo {
        id: ComboId(-1),
        name: "zai-direct".into(),
        strategy: openproxy_types::combos::Strategy::Priority,
        race_size: 1,
        ..Default::default()
    };
    let mut ctx = crate::context::PipelineContext::new(req, pipeline);
    ctx.combo = Some(combo);
    ctx.current_target = Some(target);
    ctx.target_format = Some(openproxy_types::TargetFormat::Anthropic);
    ctx.is_streaming = Some(false);
    ctx.resolved_timeouts = Some(ctx.pipeline.config.defaults);
    ctx.body_bytes = Some(bytes::Bytes::from(
        serde_json::json!({
            "model": STARTER_MODEL,
            "max_tokens": 64,
            "messages": [{"role": "user", "content": "hi"}]
        })
        .to_string(),
    ));
    ctx.zai_route = Some(prepared);

    let chain = crate::pipeline_chain![crate::stages::target::DispatchStage];
    let res = chain.execute(ctx).await.expect("dispatch stage result");
    assert_eq!(res.status_code, 403);
    assert!(
        matches!(
            res.error,
            Some(CoreError::MaskedUpstream { status: 502, .. })
        ),
        "unrecovered zai exhaustion must be masked by sanitize_errors, got: {:?}",
        res.error
    );
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), starter_handle).await;
}
