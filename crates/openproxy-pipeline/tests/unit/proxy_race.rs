use super::*;

#[tokio::test]
async fn discard_sink_in_proxy_race_never_creates_closed_dummy_channel() {
    let (sink, tokens, preserve_discard) =
        build_proxy_race_sink(Some(&crate::race_sink::StreamSink::Discard), 2);
    assert!(preserve_discard);
    assert_eq!(tokens.len(), 2);
    assert_eq!(
        sink.handle(0).send(bytes::Bytes::from_static(b"ok")).await,
        Ok(())
    );
    assert!(tokens[1].is_cancelled());
}

#[tokio::test]
async fn direct_sink_in_proxy_race_forwards_to_client_channel() {
    let (tx, mut rx) = tokio::sync::mpsc::channel(4);
    let direct = crate::race_sink::StreamSink::direct(tx);
    let (sink, tokens, preserve_discard) = build_proxy_race_sink(Some(&direct), 2);
    assert!(!preserve_discard);
    assert_eq!(tokens.len(), 2);
    sink.handle(0)
        .send(bytes::Bytes::from_static(b"hello"))
        .await
        .expect("direct sink send must succeed");
    assert_eq!(rx.recv().await.expect("chunk received"), "hello");
}

#[tokio::test(flavor = "multi_thread")]
async fn run_proxy_race_with_discard_sink_materializes_final_response_and_cancels_loser() {
    use openproxy_adapters::adapters::{AdapterFormat, ProviderAdapterEnum};
    use openproxy_types::TargetFormat;
    use openproxy_types::combos::{Combo, ComboTarget, PriorityMode, Strategy};
    use openproxy_types::ids::{ComboId, ComboTargetId, ModelId, ModelRowId, ProviderId};
    use openproxy_types::models::Model;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    // Fast HTTP proxy that immediately returns a valid OpenAI JSON completion.
    let fast_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind fast proxy");
    let fast_addr = fast_listener.local_addr().expect("fast addr");
    let slow_accepted = Arc::new(tokio::sync::Notify::new());
    let slow_accepted_wait = Arc::clone(&slow_accepted);
    let fast_task = tokio::spawn(async move {
        async fn read_until_headers_end(sock: &mut tokio::net::TcpStream) -> Vec<u8> {
            let mut acc = Vec::new();
            let mut buf = [0u8; 2048];
            loop {
                let n = sock.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                acc.extend_from_slice(&buf[..n]);
                if acc.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            acc
        }
        if let Ok((mut sock, _)) = fast_listener.accept().await {
            let first = read_until_headers_end(&mut sock).await;
            let req_bytes = if first.starts_with(b"CONNECT ") {
                let _ = sock
                    .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                    .await;
                let _ = sock.flush().await;
                read_until_headers_end(&mut sock).await
            } else {
                first
            };
            // Drain request body if Content-Length is present so Linux doesn't RST on close.
            if let Some(hdr_end) = req_bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                let hdr_str = String::from_utf8_lossy(&req_bytes[..hdr_end]);
                let cl = hdr_str
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().ok())?
                    })
                    .unwrap_or(0);
                let have = req_bytes.len().saturating_sub(hdr_end + 4);
                let mut rem = cl.saturating_sub(have);
                let mut tmp = [0u8; 1024];
                while rem > 0 {
                    let n = sock.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        break;
                    }
                    rem = rem.saturating_sub(n);
                }
            }
            let body = concat!(
                "data: {\"id\":\"chatcmpl-fast\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m-fast\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"fast proxy won\"},\"finish_reason\":null}]}\n\n",
                "data: {\"id\":\"chatcmpl-fast\",\"object\":\"chat.completion.chunk\",\"created\":1,\"model\":\"m-fast\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":4,\"completion_tokens\":3,\"total_tokens\":7}}\n\n",
                "data: [DONE]\n\n"
            );
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = tokio::time::timeout(
                std::time::Duration::from_secs(2),
                slow_accepted_wait.notified(),
            )
            .await;
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.flush().await;
        }
    });

    // Slow HTTP proxy that stalls until the losing lane is cancelled and closes the socket.
    let slow_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind slow proxy");
    let slow_addr = slow_listener.local_addr().expect("slow addr");
    let slow_cancelled = Arc::new(AtomicBool::new(false));
    let slow_cancelled_clone = Arc::clone(&slow_cancelled);
    let slow_task = tokio::spawn(async move {
        if let Ok((mut sock, _)) = slow_listener.accept().await {
            let mut buf = [0u8; 2048];
            let _ = sock.read(&mut buf).await;
            slow_accepted.notify_one();
            // Wait for peer EOF caused by race_cancel aborting the losing request.
            let mut drain = [0u8; 64];
            let _ = tokio::time::timeout(std::time::Duration::from_secs(3), sock.read(&mut drain))
                .await;
            slow_cancelled_clone.store(true, Ordering::Release);
        }
    });

    let (_pool, conn_arc, _path) = crate::test_utils::fresh_pool();
    let caller = crate::test_utils::seed_test_api_key(&conn_arc.lock());
    let master_key = Arc::new(openproxy_db::secrets::MasterKey::generate().expect("master key"));
    let mut cfg = crate::test_utils::test_config(Arc::clone(&master_key));
    let mut mock_adapter = crate::test_utils::MockAdapter::new(
        "prov-proxy-race",
        "http://upstream.invalid/v1/chat/completions",
        AdapterFormat::Openai,
    );
    mock_adapter.config.allow_loopback = true;
    cfg.adapters = Arc::new(vec![ProviderAdapterEnum::Mock(Box::new(mock_adapter))]);
    cfg.racing.abort_grace_ms = 100;
    let pipeline = crate::Pipeline::new(conn_arc, cfg);

    let combo = Combo {
        id: ComboId(700),
        name: "proxy-race-discard".into(),
        strategy: Strategy::Priority,
        priority_mode: PriorityMode::Strict,
        race_size: 1,
        ..Default::default()
    };
    let target = crate::context::ResolvedTarget {
        target: ComboTarget {
            id: ComboTargetId(701),
            combo_id: ComboId(700),
            provider_id: ProviderId::new("prov-proxy-race"),
            model_row_id: Some(ModelRowId(701)),
            priority_order: 1,
            weight: 1,
            ..Default::default()
        },
        model: Model {
            row_id: ModelRowId(701),
            provider_id: ProviderId::new("prov-proxy-race"),
            model_id: ModelId::new("m-fast"),
            target_format: TargetFormat::Openai,
            ..Default::default()
        },
        api_key: "sk-test".into(),
        ..Default::default()
    };

    let (mut req, _rx) = crate::test_utils::make_request(ComboId(700));
    req.api_key_id = Some(caller);
    req.stream_sink = Some(crate::race_sink::StreamSink::Discard);

    let candidates = vec![
        ("proxy-fast".to_string(), format!("http://{fast_addr}")),
        ("proxy-slow".to_string(), format!("http://{slow_addr}")),
    ];

    let result = run_proxy_race(&pipeline, req, &combo, &target, candidates, 1).await;
    let _ = fast_task.await;
    let _ = tokio::time::timeout(std::time::Duration::from_secs(2), slow_task).await;

    assert_eq!(result.status_code, 200, "err={:?}", result.error);
    assert!(
        result.error.is_none(),
        "unexpected error: {:?}",
        result.error
    );
    let final_resp = result
        .final_response
        .expect("Discard proxy race must materialize final_response");
    assert_eq!(
        final_resp.choices[0].message.content,
        Some(serde_json::Value::String("fast proxy won".into()))
    );
    assert!(
        slow_cancelled.load(Ordering::Acquire),
        "losing proxy lane must be cancelled promptly"
    );
}
