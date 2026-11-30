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
