//! End-to-end tests for the SSE bridge, FIFO ordering of data and terminal errors,
//! and wire cut behavior across supported protocols.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use bytes::Bytes;
use futures::StreamExt;
use http_body_util::BodyExt;
use tower::ServiceExt;

use openproxy_core::AppConfig;
use openproxy_core::admin::providers::{CreateProviderInput, create_provider};
use openproxy_core::admin::{CreateCustomModelInput, create_custom_model};
use openproxy_core::api_keys::CreateApiKeyInput;
use openproxy_db::DbPool;
use openproxy_db::combos::{AddTargetInput, add_target, create_combo};
use openproxy_db::secrets::MasterKey;
use openproxy_types::combos::Strategy;
use openproxy_types::ids::ComboId;
use openproxy_types::{EndpointKind, OpenAIRequest, TargetFormat};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use crate::disconnect::CancelWatch;
use crate::router::build_router;
use crate::services::pipeline_runner::{PipelineRunner, PrepareRequestParams};
use crate::state::AppState;

const PARTIAL_CHUNK: &str = "data: {\"id\":\"chunk-1\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"partial-wire-content\"},\"finish_reason\":null}]}\n\n";

const SECOND_TARGET_CHUNK: &str = "data: {\"id\":\"chunk-second\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"replacement-chunk\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";

/// Spawn a mock TCP server simulating upstream socket behaviors:
/// - If `cut_midstream` is true: writes partial valid SSE frame and abruptly closes socket.
/// - If `cut_midstream` is false: closes socket immediately before sending any HTTP response.
/// - Subsequent requests (if any) return a valid replacement stream.
async fn spawn_mock_upstream(
    cut_midstream: bool,
    hits_counter: Arc<AtomicUsize>,
) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind upstream TCP listener");
    let addr = listener.local_addr().expect("local addr");

    let server_task = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };

            let hits = Arc::clone(&hits_counter);
            tokio::spawn(async move {
                let mut req_buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let header_len = loop {
                    let n = match socket.read(&mut chunk).await {
                        Ok(n) if n > 0 => n,
                        _ => return,
                    };
                    req_buf.extend_from_slice(&chunk[..n]);
                    if let Some(pos) = req_buf.windows(4).position(|w| w == b"\r\n\r\n") {
                        break pos + 4;
                    }
                };

                let headers_str = String::from_utf8_lossy(&req_buf[..header_len]);
                let content_len = headers_str
                    .lines()
                    .filter_map(|l| l.split_once(':'))
                    .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                    .and_then(|(_, v)| v.trim().parse::<usize>().ok())
                    .unwrap_or(0);

                while req_buf.len() < header_len + content_len {
                    let n = match socket.read(&mut chunk).await {
                        Ok(n) if n > 0 => n,
                        _ => return,
                    };
                    req_buf.extend_from_slice(&chunk[..n]);
                }

                let attempt = hits.fetch_add(1, Ordering::SeqCst);
                if attempt == 0 {
                    if cut_midstream {
                        let header = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: 999999\r\nconnection: close\r\n\r\n";
                        let _ = socket.write_all(header.as_bytes()).await;
                        let _ = socket.write_all(PARTIAL_CHUNK.as_bytes()).await;
                        let _ = socket.flush().await;
                        tokio::time::sleep(Duration::from_millis(30)).await;
                    }
                    // Abrupt closure: no DONE, no replacement
                    let _ = socket.shutdown().await;
                } else {
                    let body = SECOND_TARGET_CHUNK;
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = socket.write_all(resp.as_bytes()).await;
                    let _ = socket.flush().await;
                    let _ = socket.shutdown().await;
                }
            });
        }
    });

    (addr, server_task)
}

struct TestEnv {
    state: AppState,
    client_key: String,
    combo_id: ComboId,
    hits_p1: Arc<AtomicUsize>,
    hits_p2: Arc<AtomicUsize>,
    _servers: Vec<tokio::task::JoinHandle<()>>,
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        for task in &self._servers {
            task.abort();
        }
    }
}

async fn setup_test_env(cut_p1_midstream: bool) -> TestEnv {
    // SSRF bypass comes from the test build feature/environment, not unsafe
    // process-global environment mutation from a concurrent async test.

    let hits_p1 = Arc::new(AtomicUsize::new(0));
    let hits_p2 = Arc::new(AtomicUsize::new(0));

    let (addr1, task1) = spawn_mock_upstream(cut_p1_midstream, Arc::clone(&hits_p1)).await;
    let (addr2, task2) = spawn_mock_upstream(false, Arc::clone(&hits_p2)).await;

    let pool = Arc::new(
        DbPool::test_pool_with_prefix("bridge-e2e-wire").expect("create test sqlite pool"),
    );
    let master_key = Arc::new(MasterKey::generate().expect("generate master key"));
    let mut config = AppConfig::default();
    config.retries.max_attempts = 2;
    config.retries.backoff_base_ms = 0;
    config.racing.max_race_size = 1;

    let adapters = Arc::new(parking_lot::RwLock::new(Arc::new(Vec::new())));
    let state = AppState::for_test(config, Arc::clone(&pool), Arc::clone(&master_key), adapters);

    state.discovery_scheduler().cancel();
    state.supervisor().shutdown();
    state.discovery_scheduler().shutdown_and_wait().await;
    state.supervisor().shutdown_and_wait().await;

    let (combo_id, client_key) = pool
        .spawn_write({
            let master_key = Arc::clone(&master_key);
            move |conn| {
                let combo_id = create_combo(conn, "bridge-combo", Strategy::Priority, 1)?;

                for (name, addr, priority) in [("wire-p1", addr1, 1), ("wire-p2", addr2, 2)] {
                    let p_id = create_provider(
                        conn,
                        CreateProviderInput {
                            id: name.into(),
                            name: name.into(),
                            base_url: format!("http://{addr}/v1"),
                            auth_type: "bearer".into(),
                            format: "openai".into(),
                            extra_headers_json: None,
                            rate_limit_scope: None,
                            stream_mode: None,
                            prompt_cache_ttl: None,
                            allow_loopback: None,
                        },
                    )?;

                    openproxy_core::admin::create_account(
                        conn,
                        &master_key,
                        openproxy_core::admin::CreateAccountInput {
                            provider_id: name.into(),
                            api_key: Some("sk-test-mock-key".into()),
                            label: Some(format!("{name}-acc")),
                            priority: Some(10),
                            extra_config_json: None,
                        },
                    )?;

                    let m_id = create_custom_model(
                        conn,
                        CreateCustomModelInput {
                            provider_id: name.into(),
                            model_id: "test-model".into(),
                            display_name: Some(format!("{name} model")),
                            target_format: "openai".into(),
                            ttl_seconds: 3600,
                            model_type: Some("chat".into()),
                        },
                    )?;

                    add_target(
                        conn,
                        AddTargetInput {
                            combo_id,
                            provider_id: p_id,
                            account_id: None,
                            model_row_id: Some(m_id),
                            sub_combo_id: None,
                            priority_order: priority,
                            description: None,
                            selected_accounts: None,
                            reserve: false,
                            client_profile: None,
                        },
                    )?;
                }

                let (_rec, plaintext) = openproxy_core::api_keys::create(
                    conn,
                    CreateApiKeyInput {
                        label: Some("client-key".into()),
                        scopes: vec!["chat".into()],
                        allowed_models: None,
                        allowed_combos: None,
                        blacklisted_providers: None,
                        allowed_providers: None,
                        blacklisted_models: None,
                        only_whitelisted: false,
                        expires_at: None,
                        zdr: false,
                    },
                    "test_setup",
                )?;

                Ok((combo_id, plaintext))
            }
        })
        .await
        .expect("seed database");

    state
        .rebuild_adapters()
        .await
        .expect("rebuild custom adapters");

    TestEnv {
        state,
        client_key,
        combo_id,
        hits_p1,
        hits_p2,
        _servers: vec![task1, task2],
    }
}

/// Helper: run bridge directly using PipelineRunner's real build_pipeline and spawn_streaming_bridge.
async fn run_runner_bridge_with_cut(
    cut_midstream: bool,
    target_format: TargetFormat,
) -> (String, usize, usize) {
    let env = setup_test_env(cut_midstream).await;
    // The pipeline refuses unattributed executions (2026-11-11 ghost-request
    // fix): give the bridge run a real chat key to record usage against.
    let api_key_id = {
        let w = env.state.db_pool().writer();
        w.execute(
            "INSERT INTO api_keys (key_hash, key_prefix, label, scopes_json, \
                    allowed_models_json, allowed_combos_json, expires_at, created_by) \
                 VALUES (?1, ?2, ?3, ?4, NULL, NULL, NULL, 'test')",
            rusqlite::params![
                openproxy_core::api_keys::hash_key("bridge-test-key"),
                "bridge-test-",
                "bridge-test",
                "[\"chat\"]",
            ],
        )
        .unwrap();
        w.last_insert_rowid()
    };
    let pipeline = PipelineRunner::build_pipeline(&env.state);

    let cancel = CancelWatch::new();
    let openai_req = Arc::new(OpenAIRequest {
        model: "bridge-combo".into(),
        stream: true,
        ..Default::default()
    });

    let prepared = PipelineRunner::prepare_request(PrepareRequestParams {
        state: &env.state,
        headers: &HeaderMap::new(),
        cancel,
        openai_req,
        raw_request_body: Bytes::from_static(b"{\"model\":\"bridge-combo\",\"stream\":true}"),
        api_key_id: Some(openproxy_types::ids::ApiKeyId(api_key_id)),
        combo_id: env.combo_id,
        combo_override: None,
        targets_override: None,
        endpoint_kind: EndpointKind::Chat,
        zdr: false,
    });

    let mut stream = PipelineRunner::spawn_streaming_bridge(
        pipeline,
        prepared.req,
        prepared.done_tx,
        prepared.stream_rx,
        target_format,
    )
    .await
    .expect("bridge must commit HTTP 200 once first real token arrives");

    let mut collected = Vec::new();
    while let Some(chunk) = stream.next().await {
        collected.extend_from_slice(&chunk);
    }

    let wire = String::from_utf8_lossy(&collected).to_string();
    let hits1 = env.hits_p1.load(Ordering::SeqCst);
    let hits2 = env.hits_p2.load(Ordering::SeqCst);
    (wire, hits1, hits2)
}

#[tokio::test]
async fn test_bridge_fifo_order_openai_format() {
    // Runs on a big-stack thread: the full e2e pipeline future needs more
    // stack than the test thread provides in debug builds (see run_with_big_stack).
    run_with_big_stack(|| async {
        // Upstream sends 1 valid chunk, then disconnects.
        // Invariants:
        // 1. Partial chunk arrives first.
        // 2. Terminal error frame arrives in the exact SAME stream after the partial chunk.
        // 3. No replacement chunk (retry halted because stream committed).
        // 4. No [DONE] terminator.
        // 5. hits_p1 == 1, hits_p2 == 0 despite retry limit = 2 and p2 available.
        let (wire, hits1, hits2) = run_runner_bridge_with_cut(true, TargetFormat::Openai).await;

        assert_eq!(hits1, 1, "first target must be hit exactly once");
        assert_eq!(
            hits2, 0,
            "second target must NOT be attempted after partial output was committed"
        );

        let partial_pos = wire.find("partial-wire-content");
        let error_pos = wire.find("\"error\":");

        assert!(
            partial_pos.is_some(),
            "wire must contain the initial partial data frame: {wire}"
        );
        assert!(
            error_pos.is_some(),
            "wire must contain terminal error frame: {wire}"
        );
        assert!(
            partial_pos.unwrap() < error_pos.unwrap(),
            "FIFO invariant violated: error frame preceded data frame: {wire}"
        );

        assert!(
            !wire.contains("replacement-chunk"),
            "replacement chunk from second target must NEVER appear: {wire}"
        );
        assert!(
            !wire.contains("[DONE]"),
            "[DONE] frame must NEVER be emitted on upstream cut: {wire}"
        );
    });
}

#[path = "services__pipeline_runner_tests_extra.rs"]
mod extra;
use extra::run_with_big_stack;

#[test]
fn chunk_has_meaningful_token_distinguishes_empty_headers_from_tokens() {
    use openproxy_pipeline::sse::sse_chunk_has_meaningful_token_for_format;

    assert!(!sse_chunk_has_meaningful_token_for_format(
        b": keep-alive\n\n",
        TargetFormat::Openai,
    ));
    assert!(!sse_chunk_has_meaningful_token_for_format(
        b"data: [DONE]\n\n",
        TargetFormat::Openai,
    ));
    assert!(!sse_chunk_has_meaningful_token_for_format(
        b"data: {\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"\"},\"finish_reason\":null}]}\n\n",
        TargetFormat::Openai,
    ));
    assert!(sse_chunk_has_meaningful_token_for_format(
        b"data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"},\"finish_reason\":null}]}\n\n",
        TargetFormat::Openai,
    ));
    assert!(sse_chunk_has_meaningful_token_for_format(
        b"data: {\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"step\"},\"finish_reason\":null}]}\n\n",
        TargetFormat::Openai,
    ));
    assert!(sse_chunk_has_meaningful_token_for_format(
        b"data: {\"choices\":[{\"index\":0,\"delta\":{\"reasoning\":\"step\"},\"finish_reason\":null}]}\n\n",
        TargetFormat::Openai,
    ));
    assert!(sse_chunk_has_meaningful_token_for_format(
        b"data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"function\":{\"name\":\"lookup\"}}]},\"finish_reason\":null}]}\n\n",
        TargetFormat::Openai,
    ));
}

#[tokio::test]
async fn pre_token_upstream_failure_returns_http_error_instead_of_200_sse() {
    run_with_big_stack(|| async {
        use tokio::io::AsyncWriteExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let _ = tokio::io::AsyncReadExt::read(&mut sock, &mut buf).await;
                    let body = r#"{"error":{"message":"rate limited"}}"#;
                    let resp = format!(
                        "HTTP/1.1 429 Too Many Requests\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });

        let env = setup_test_env(false).await;
        {
            let w = env.state.db_pool().writer();
            w.execute(
                "UPDATE providers SET base_url = ?1",
                rusqlite::params![format!("http://{addr}/v1")],
            )
            .unwrap();
        }
        env.state
            .rebuild_adapters()
            .await
            .expect("rebuild adapters for 429 mock");
        let api_key_id = {
            let w = env.state.db_pool().writer();
            w.execute(
                "INSERT INTO api_keys (key_hash, key_prefix, label, scopes_json, \
                        allowed_models_json, allowed_combos_json, expires_at, created_by) \
                     VALUES (?1, ?2, ?3, ?4, NULL, NULL, NULL, 'test')",
                rusqlite::params![
                    openproxy_core::api_keys::hash_key("bridge-429-key"),
                    "bridge-429-",
                    "bridge-429",
                    "[\"chat\"]",
                ],
            )
            .unwrap();
            w.last_insert_rowid()
        };
        let pipeline = PipelineRunner::build_pipeline(&env.state);
        let prepared = PipelineRunner::prepare_request(PrepareRequestParams {
            state: &env.state,
            headers: &HeaderMap::new(),
            cancel: CancelWatch::new(),
            openai_req: Arc::new(OpenAIRequest {
                model: "bridge-combo".into(),
                stream: true,
                ..Default::default()
            }),
            raw_request_body: Bytes::from_static(b"{\"model\":\"bridge-combo\",\"stream\":true}"),
            api_key_id: Some(openproxy_types::ids::ApiKeyId(api_key_id)),
            combo_id: env.combo_id,
            combo_override: None,
            targets_override: None,
            endpoint_kind: EndpointKind::Chat,
            zdr: false,
        });

        let res = PipelineRunner::spawn_streaming_bridge(
            pipeline,
            prepared.req,
            prepared.done_tx,
            prepared.stream_rx,
            TargetFormat::Openai,
        )
        .await;
        server_task.abort();

        let Err(err) = res else {
            panic!("must NOT commit HTTP 200 SSE when upstream fails before first token");
        };
        assert_eq!(
            err.0.http_status(),
            429,
            "must preserve real 429 HTTP status, got: {}",
            err.0
        );
    });
}

#[tokio::test]
async fn pre_token_client_disconnect_fires_cancel_watch() {
    use axum::Router;
    use axum::middleware::from_fn;
    use axum::routing::post;

    let (watch_tx, watch_rx) = tokio::sync::oneshot::channel::<CancelWatch>();
    let watch_tx = Arc::new(tokio::sync::Mutex::new(Some(watch_tx)));
    let app = Router::new()
        .route(
            "/slow",
            post({
                let watch_tx = Arc::clone(&watch_tx);
                move |req: Request<Body>| async move {
                    if let Some(cancel) = req.extensions().get::<CancelWatch>().cloned()
                        && let Some(tx) = watch_tx.lock().await.take()
                    {
                        let _ = tx.send(cancel);
                    }
                    // Simulate awaiting first token indefinitely.
                    std::future::pending::<()>().await;
                    StatusCode::OK
                }
            }),
        )
        .layer(from_fn(crate::disconnect::client_disconnect_middleware));

    let req = Request::builder()
        .method(Method::POST)
        .uri("/slow")
        .body(Body::empty())
        .unwrap();

    let mut fut = Box::pin(app.oneshot(req));

    let mut cancel = tokio::select! {
        _ = &mut fut => panic!("handler must not complete"),
        cw = watch_rx => cw.expect("receive cancel watch"),
    };
    assert_eq!(*cancel.rx.borrow(), None);

    // Drop the in-flight HTTP request future before response headers are returned.
    drop(fut);

    tokio::time::timeout(Duration::from_secs(1), cancel.rx.changed())
        .await
        .expect("CancelWatch must fire immediately on pre-token disconnect")
        .expect("watch channel open");
    assert_eq!(
        *cancel.rx.borrow(),
        Some(openproxy_types::CancelReason::ClientDisconnected)
    );
}

#[tokio::test]
async fn pre_token_empty_delta_then_cut_fails_over_cleanly_to_second_target() {
    run_with_big_stack(|| async {
        // Target 1: emits 20 keepalives + empty role-only delta, then abruptly closes socket.
        let l1 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr1 = l1.local_addr().unwrap();
        let t1_hits = Arc::new(AtomicUsize::new(0));
        let t1_hits_c = Arc::clone(&t1_hits);
        let s1 = tokio::spawn(async move {
            while let Ok((mut sock, _)) = l1.accept().await {
                let hits = Arc::clone(&t1_hits_c);
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let _ = sock.read(&mut buf).await;
                    hits.fetch_add(1, Ordering::SeqCst);
                    let hdr = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: 999999\r\nconnection: close\r\n\r\n";
                    let _ = sock.write_all(hdr.as_bytes()).await;
                    for _ in 0..20 {
                        let _ = sock.write_all(b": keep-alive\n\n").await;
                    }
                    let empty_role = "data: {\"id\":\"t1-leak\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"\"},\"finish_reason\":\"error\"}]}\n\ndata: [DONE]\n\n";
                    let _ = sock.write_all(empty_role.as_bytes()).await;
                    let _ = sock.flush().await;
                    drop(sock);
                });
            }
        });

        // Target 2: returns a real reasoning_content token and finishes cleanly.
        let l2 = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr2 = l2.local_addr().unwrap();
        let s2 = tokio::spawn(async move {
            while let Ok((mut sock, _)) = l2.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let _ = sock.read(&mut buf).await;
                    let body = "data: {\"id\":\"t2-ok\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"reasoning_content\":\"thought-1\"},\"finish_reason\":null}]}\n\ndata: {\"id\":\"t2-ok\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"done\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });

        let env = setup_test_env(false).await;
        {
            let w = env.state.db_pool().writer();
            w.execute(
                "UPDATE providers SET base_url = ?1 WHERE id = 'wire-p1'",
                rusqlite::params![format!("http://{addr1}/v1")],
            )
            .unwrap();
            w.execute(
                "UPDATE providers SET base_url = ?1 WHERE id = 'wire-p2'",
                rusqlite::params![format!("http://{addr2}/v1")],
            )
            .unwrap();
        }
        env.state
            .rebuild_adapters()
            .await
            .expect("rebuild adapters");

        let app = build_router(env.state.clone());
        let req = Request::builder()
            .method(Method::POST)
            .uri("/v1/chat/completions")
            .header("authorization", format!("Bearer {}", env.client_key))
            .header("content-type", "application/json")
            .body(Body::from(
                r#"{"model":"bridge-combo","stream":true,"messages":[{"role":"user","content":"hi"}]}"#,
            ))
            .unwrap();
        let resp = app.oneshot(req).await.unwrap();
        let status = resp.status();
        let body = resp.into_body().collect().await.unwrap().to_bytes();
        let wire = String::from_utf8_lossy(&body);

        s1.abort();
        s2.abort();

        assert_eq!(status, StatusCode::OK, "expected failover to T2: {wire}");
        assert!(
            t1_hits.load(Ordering::SeqCst) >= 1,
            "T1 should have been tried"
        );
        assert!(
            wire.contains("thought-1"),
            "expected T2 reasoning token: {wire}"
        );
        assert!(
            !wire.contains("t1-leak"),
            "T1 uncommitted empty delta must NOT leak into T2 stream: {wire}"
        );
    });
}

#[tokio::test]
async fn pre_token_429_returns_http_429_json_across_all_streaming_endpoints() {
    run_with_big_stack(|| async {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let _ = sock.read(&mut buf).await;
                    let body = r#"{"error":{"message":"rate limited"}}"#;
                    let resp = format!(
                        "HTTP/1.1 429 Too Many Requests\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = sock.write_all(resp.as_bytes()).await;
                    let _ = sock.shutdown().await;
                });
            }
        });

        let cases = [
            (
                "/v1/chat/completions",
                r#"{"model":"bridge-combo","stream":true,"messages":[{"role":"user","content":"hi"}]}"#,
            ),
            (
                "/v1/messages",
                r#"{"model":"bridge-combo","stream":true,"max_tokens":16,"messages":[{"role":"user","content":"hi"}]}"#,
            ),
            (
                "/v1/responses",
                r#"{"model":"bridge-combo","stream":true,"input":"hi"}"#,
            ),
        ];

        for (uri, payload) in cases {
            let env = setup_test_env(false).await;
            {
                let w = env.state.db_pool().writer();
                w.execute(
                    "UPDATE providers SET base_url = ?1",
                    rusqlite::params![format!("http://{addr}/v1")],
                )
                .unwrap();
            }
            env.state
                .rebuild_adapters()
                .await
                .expect("rebuild adapters");
            let app = build_router(env.state.clone());
            let req = Request::builder()
                .method(Method::POST)
                .uri(uri)
                .header("authorization", format!("Bearer {}", env.client_key))
                .header("content-type", "application/json")
                .body(Body::from(payload))
                .unwrap();
            let resp = app.oneshot(req).await.unwrap();
            let status = resp.status();
            let ct = resp
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            let body = resp.into_body().collect().await.unwrap().to_bytes();
            assert_eq!(
                status,
                StatusCode::TOO_MANY_REQUESTS,
                "{uri} must return 429, not 200 SSE; body={}",
                String::from_utf8_lossy(&body)
            );
            assert!(
                ct.contains("application/json"),
                "{uri} must return JSON content-type, got {ct}"
            );
        }

        server.abort();
    });
}
