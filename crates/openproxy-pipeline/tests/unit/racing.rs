use super::*;

#[tokio::test]
async fn build_race_sink_supports_discard_and_none_without_error() {
    let (discard_sink, discard_tokens, preserve_discard) =
        build_race_sink(Some(&crate::race_sink::StreamSink::Discard), 2);
    assert!(preserve_discard);
    assert_eq!(discard_tokens.len(), 2);
    assert_eq!(
        discard_sink
            .handle(0)
            .send(bytes::Bytes::from_static(b"ok"))
            .await,
        Ok(())
    );
    assert!(discard_tokens[1].is_cancelled());

    let (none_sink, none_tokens, preserve_none) = build_race_sink(None, 2);
    assert!(preserve_none);
    assert_eq!(none_tokens.len(), 2);
    assert_eq!(
        none_sink
            .handle(0)
            .send(bytes::Bytes::from_static(b"ok"))
            .await,
        Ok(())
    );
    assert!(none_tokens[1].is_cancelled());
}

#[tokio::test]
async fn build_race_sink_direct_forwards_to_client_channel() {
    let (tx, mut rx) = tokio::sync::mpsc::channel(4);
    let direct = crate::race_sink::StreamSink::direct(tx);
    let (sink, tokens, preserve_discard) = build_race_sink(Some(&direct), 2);
    assert!(!preserve_discard);
    assert_eq!(tokens.len(), 2);
    sink.handle(0)
        .send(bytes::Bytes::from_static(b"hello"))
        .await
        .expect("direct sink send must succeed");
    assert_eq!(rx.recv().await.expect("chunk received"), "hello");
}

#[tokio::test(flavor = "multi_thread")]
async fn run_race_with_discard_sink_materializes_final_response_without_missing_sink_error() {
    use openproxy_adapters::adapters::{AdapterFormat, ProviderAdapterEnum};
    use openproxy_types::TargetFormat;
    use openproxy_types::combos::{Combo, ComboTarget, PriorityMode, Strategy};
    use openproxy_types::ids::{ComboId, ComboTargetId, ModelId, ModelRowId, ProviderId};
    use openproxy_types::models::Model;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let fast_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind fast upstream");
    let fast_addr = fast_listener.local_addr().expect("fast addr");
    let fast_task = tokio::spawn(async move {
        if let Ok((mut sock, _)) = fast_listener.accept().await {
            let mut buf = [0u8; 4096];
            let _ = sock.read(&mut buf).await;
            let body = concat!(
                "data: {\"id\":\"chatcmpl-race-fast\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m-fast\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"race discard won\"},\"finish_reason\":null}]}\n\n",
                "data: {\"id\":\"chatcmpl-race-fast\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m-fast\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":4,\"completion_tokens\":3,\"total_tokens\":7}}\n\n",
                "data: [DONE]\n\n"
            );
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.flush().await;
        }
    });

    let slow_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind slow upstream");
    let slow_addr = slow_listener.local_addr().expect("slow addr");
    let slow_task = tokio::spawn(async move {
        if let Ok((mut sock, _)) = slow_listener.accept().await {
            let mut buf = [0u8; 2048];
            let _ = sock.read(&mut buf).await;
            let mut drain = [0u8; 64];
            let _ = tokio::time::timeout(std::time::Duration::from_secs(3), sock.read(&mut drain))
                .await;
        }
    });

    let (_pool, conn_arc, _path) = crate::test_utils::fresh_pool();
    let caller = crate::test_utils::seed_test_api_key(&conn_arc.lock());
    let master_key = Arc::new(openproxy_db::secrets::MasterKey::generate().expect("master key"));
    let mut cfg = crate::test_utils::test_config(Arc::clone(&master_key));

    let mut fast_adapter = crate::test_utils::MockAdapter::new(
        "prov-race-fast",
        &format!("http://{fast_addr}/v1/chat/completions"),
        AdapterFormat::Openai,
    );
    fast_adapter.config.allow_loopback = true;
    let mut slow_adapter = crate::test_utils::MockAdapter::new(
        "prov-race-slow",
        &format!("http://{slow_addr}/v1/chat/completions"),
        AdapterFormat::Openai,
    );
    slow_adapter.config.allow_loopback = true;
    cfg.adapters = Arc::new(vec![
        ProviderAdapterEnum::Mock(Box::new(fast_adapter)),
        ProviderAdapterEnum::Mock(Box::new(slow_adapter)),
    ]);
    cfg.racing.abort_grace_ms = 100;
    let pipeline = crate::Pipeline::new(conn_arc, cfg);

    let combo = Combo {
        id: ComboId(800),
        name: "race-discard-combo".into(),
        strategy: Strategy::Priority,
        priority_mode: PriorityMode::Strict,
        race_size: 2,
        ..Default::default()
    };

    let targets = vec![
        crate::context::ResolvedTarget {
            target: ComboTarget {
                id: ComboTargetId(801),
                combo_id: ComboId(800),
                provider_id: ProviderId::new("prov-race-fast"),
                model_row_id: Some(ModelRowId(801)),
                priority_order: 1,
                weight: 1,
                ..Default::default()
            },
            model: Model {
                row_id: ModelRowId(801),
                provider_id: ProviderId::new("prov-race-fast"),
                model_id: ModelId::new("m-fast"),
                target_format: TargetFormat::Openai,
                ..Default::default()
            },
            api_key: "sk-fast".into(),
            ..Default::default()
        },
        crate::context::ResolvedTarget {
            target: ComboTarget {
                id: ComboTargetId(802),
                combo_id: ComboId(800),
                provider_id: ProviderId::new("prov-race-slow"),
                model_row_id: Some(ModelRowId(802)),
                priority_order: 2,
                weight: 1,
                ..Default::default()
            },
            model: Model {
                row_id: ModelRowId(802),
                provider_id: ProviderId::new("prov-race-slow"),
                model_id: ModelId::new("m-slow"),
                target_format: TargetFormat::Openai,
                ..Default::default()
            },
            api_key: "sk-slow".into(),
            ..Default::default()
        },
    ];

    let (mut req, _rx) = crate::test_utils::make_request(ComboId(800));
    req.api_key_id = Some(caller);
    req.stream_sink = Some(crate::race_sink::StreamSink::Discard);

    let outcome = run_race(&pipeline, req, &combo, targets, 2).await;
    let _ = fast_task.await;
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), slow_task).await;

    assert_eq!(
        outcome.result.status_code, 200,
        "err={:?}",
        outcome.result.error
    );
    assert!(
        outcome.result.error.is_none(),
        "Discard race must not fail with missing direct stream sink: {:?}",
        outcome.result.error
    );
    let final_resp = outcome
        .result
        .final_response
        .expect("Discard race must materialize final_response");
    assert_eq!(
        final_resp.choices[0].message.content,
        Some(serde_json::Value::String("race discard won".into()))
    );
}
