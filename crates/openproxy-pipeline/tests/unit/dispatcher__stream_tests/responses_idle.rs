//! Exercise the real hyper body clock and SSE pipeline, not a mock timer.
use super::*;
use openproxy_types::error::CoreError;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const START: &str =
    "data: {\"type\":\"response.output_item.added\",\"item\":{\"type\":\"reasoning\"}}\n\n";
const END: &str = "data: {\"type\":\"response.output_item.done\",\"item\":{\"type\":\"reasoning\",\"encrypted_content\":\"secret\"}}\n\n";
const MSG_START: &str =
    "data: {\"type\":\"response.output_item.added\",\"item\":{\"type\":\"message\"}}\n\n";

async fn delayed(first: &str, ceiling: u64, total: u64) -> (Option<CoreError>, Vec<u8>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let head = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n{first}"
    );
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        // Consume the test POST, including its two-byte body, before closing.
        // Closing with unread data may produce TCP RST rather than clean EOF.
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n{}") {
            assert!(request.len() < 8192);
            assert_ne!(socket.read_buf(&mut request).await.unwrap(), 0);
        }
        socket.write_all(head.as_bytes()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(450)).await;
        let _ = socket.write_all(b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"ok\"}\n\ndata: {\"type\":\"response.completed\"}\n\ndata: [DONE]\n\n").await;
    });
    let (_pool, conn, _path) = fresh_pool();
    let provider = "responses-idle";
    seed_stream_provider(&conn, provider, &url);
    let dispatcher = build_dispatcher_for_stream_test(conn);
    let (_, mut model, target, combo) = make_stream_test_entities(provider, "test");
    model.target_format = openproxy_types::TargetFormat::Responses;
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    let req =
        make_stream_pipeline_request("test", true, Some(crate::race_sink::StreamSink::direct(tx)));
    let mut t =
        crate::timeouts::Timeouts::from_config(&openproxy_types::config::TimeoutsConfig::default());
    t.ttft = Duration::from_millis(300);
    t.idle_chunk = Duration::from_millis(80);
    t.total = Duration::from_millis(total);
    let mut upstream_request = openproxy_adapters::upstream::UpstreamRequest::post_json(
        format!("{url}/responses"),
        bytes::Bytes::from_static(b"{}"),
    );
    upstream_request.is_streaming = true;
    let result = dispatcher
        .dispatch_upstream_streaming(StreamDispatchParams {
            target: &target,
            combo: &combo,
            req,
            model: &model,
            target_format: model.target_format,
            resolved_timeouts: &t,
            idle_ceiling_ms: Some(ceiling),
            started: std::time::Instant::now(),
            attempt: 1,
            race_size: 1,
            trace_id: "responses-test".into(),
            upstream_request,
        })
        .await;
    let mut bytes = Vec::new();
    while let Ok(frame) = rx.try_recv() {
        bytes.extend_from_slice(&frame);
    }
    (result.error, bytes)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn responses_hidden_silence_survives_learned_gap_then_delivers_text_only() {
    let after_done = format!("{START}{END}");
    let created = "data: {\"type\":\"response.created\"}\n\n";
    let in_progress = "data: {\"type\":\"response.in_progress\"}\n\n";
    for first in [created, in_progress, START, after_done.as_str()] {
        let (error, bytes) = delayed(first, 2_000, 4_000).await;
        assert!(error.is_none(), "{error:?}");
        let wire = String::from_utf8(bytes).unwrap();
        assert!(wire.contains("\"content\":\"ok\""), "{wire}");
        assert!(!wire.contains("output_item") && !wire.contains("reasoning\""));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn responses_idle_timeout_reports_effective_phase_and_restores_normal_gap() {
    let output_started = format!("{START}{END}{MSG_START}");
    for (first, ceiling, total, phase, ms) in [
        (START, 180, 4_000, "idle_chunk", 180),
        (START, 2_000, 230, "total", 230),
        (output_started.as_str(), 2_000, 4_000, "idle_chunk", 80),
        (
            "data: {\"type\":\"response.in_progress\"}\n\n",
            180,
            4_000,
            "idle_chunk",
            180,
        ),
        (START, 80, 4_000, "idle_chunk", 80),
        (
            ": keepalive\n\ndata: {\"type\":\"ping\"}\n\n",
            2_000,
            4_000,
            "ttft",
            300,
        ),
    ] {
        let (error, bytes) = delayed(first, ceiling, total).await;
        assert!(
            matches!(&error,Some(CoreError::UpstreamTimeout{phase:p,ms:m}) if p==phase && *m==ms),
            "expected {phase} {ms}, got {error:?}"
        );
        assert!(
            bytes.is_empty(),
            "progress must not win a race or reach the sink"
        );
    }
}

#[tokio::test]
async fn local_headers_deadline_keeps_the_ttft_phase_and_budget_under_zdr() {
    let (_pool, conn, _path) = fresh_pool();
    let provider = "local-headers";
    seed_stream_provider(&conn, provider, "http://127.0.0.1:1");
    let dispatcher = build_dispatcher_for_stream_test(conn);
    let (_, model, target, combo) = make_stream_test_entities(provider, "test");
    let mut req = make_stream_pipeline_request("test", true, None);
    req.zdr = true;
    let ctx = DispatchContext {
        attempt: 1,
        race_size: 1,
        started: std::time::Instant::now(),
        model: &model,
        proxy_url: None,
        proxy_status: None,
    };
    let result = dispatcher
        .handle_upstream_error(
            openproxy_adapters::upstream::UpstreamError::Timeout(
                openproxy_adapters::upstream::UpstreamPhase::Headers,
            ),
            req,
            &combo,
            &target,
            &ctx,
            (5_006, 5_000),
        )
        .await;
    // Usage keeps the dispatch 504. The executor receives the typed local
    // timeout (529), not a provider HTTP error, even for zero-retention keys.
    assert_eq!(result.status_code, 529);
    assert!(
        matches!(result.error, Some(CoreError::UpstreamTimeout {ref phase,ms:5_000}) if phase=="ttft"),
        "{:?}",
        result.error
    );
}
