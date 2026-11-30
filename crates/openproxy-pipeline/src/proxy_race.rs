use crate::{PipelineRequest, PipelineResult};
use openproxy_types::combos::Combo;
use openproxy_types::error::CoreError;
use openproxy_types::ids::TraceId;
use std::sync::Arc;

struct ProxyRaceContext {
    pipeline: crate::Pipeline,
    combo: Combo,
    target: crate::context::ResolvedTarget,
    proxy_id: String,
    winner: Arc<parking_lot::Mutex<Option<(PipelineResult, String)>>>,
    last_err: Arc<parking_lot::Mutex<Option<CoreError>>>,
    running: Arc<std::sync::atomic::AtomicUsize>,
    all_done: Arc<tokio::sync::Notify>,
    token: openproxy_adapters::upstream::CancellationToken,
    overall_attempt: u8,
    num_workers: u8,
}

async fn execute_proxy_worker(req: PipelineRequest, ctx: ProxyRaceContext) {
    let mut _done_guard =
        crate::racing::WorkerDoneGuard::new(Arc::clone(&ctx.running), Arc::clone(&ctx.all_done));
    if ctx.token.is_cancelled() {
        return;
    }

    let stream_sink = req.stream_sink.clone();
    let result = ctx
        .pipeline
        .execute_single(crate::SingleExecutionParams {
            req,
            combo: &ctx.combo,
            resolved_target: &ctx.target,
            attempt: ctx.overall_attempt,
            race_size: ctx.num_workers,
            total_targets: 1,
            race_cancel: &ctx.token,
        })
        .await;

    if (result.error.is_none()
        || stream_sink
            .as_ref()
            .is_some_and(crate::StreamSink::has_output))
        && stream_sink
            .as_ref()
            .is_none_or(crate::StreamSink::claim_result)
    {
        let mut w = ctx.winner.lock();
        if w.is_none() {
            *w = Some((result, ctx.proxy_id));
        }
        drop(w);
        _done_guard.mark_winner();
        return;
    }

    if let Some(e) = &result.error {
        *ctx.last_err.lock() = Some(e.clone_for_result());
    }
}

fn handle_proxy_race_winner(
    pipeline: &crate::Pipeline,
    target: &crate::context::ResolvedTarget,
    result: PipelineResult,
    win_proxy_id: String,
) -> PipelineResult {
    let conn_arc = std::sync::Arc::clone(&pipeline.conn);
    let provider_id = target.target.provider_id.clone();
    let win_id = win_proxy_id.clone();
    tokio::task::spawn_blocking(move || {
        let conn = conn_arc.lock();
        let _ = openproxy_db::providers::update_current_proxy(&conn, &provider_id, Some(&win_id));
    });
    tracing::info!(
        provider = %target.target.provider_id,
        proxy_id = %win_proxy_id,
        "incremental proxy race won: updated provider current_proxy_id"
    );
    result
}

pub async fn run_proxy_race(
    pipeline: &crate::Pipeline,
    req: PipelineRequest,
    combo: &Combo,
    target: &crate::context::ResolvedTarget,
    candidate_proxies: Vec<(String, String)>,
    overall_attempt: u8,
) -> PipelineResult {
    use std::sync::atomic::AtomicUsize;
    use tokio::sync::Notify;

    let num_workers = candidate_proxies.len();
    if num_workers == 0 {
        return PipelineResult {
            status_code: 502,
            error: Some(CoreError::NoHealthyTargets(combo.id.0)),
            final_response: None,
            attempts: overall_attempt,
            usage_tuple: None,
        };
    }

    let last_err: Arc<parking_lot::Mutex<Option<CoreError>>> =
        Arc::new(parking_lot::Mutex::new(None));
    let running = Arc::new(AtomicUsize::new(num_workers));
    let all_done = Arc::new(Notify::new());
    let winner: Arc<parking_lot::Mutex<Option<(PipelineResult, String)>>> =
        Arc::new(parking_lot::Mutex::new(None));

    let mut set: tokio::task::JoinSet<()> = tokio::task::JoinSet::new();

    let (race_sink, worker_tokens, preserve_discard_sink) =
        build_proxy_race_sink(req.stream_sink.as_ref(), num_workers);

    for (worker_idx, (proxy_id, proxy_url)) in candidate_proxies.into_iter().enumerate() {
        let mut worker_req = req.clone();
        worker_req.proxy_override = Some((proxy_id.clone(), proxy_url));
        worker_req.stream_sink = if preserve_discard_sink {
            req.stream_sink.clone()
        } else {
            let handle = race_sink.handle(worker_idx);
            Some(crate::race_sink::StreamSink::Race(handle))
        };
        worker_req.race_cancel = Some(openproxy_adapters::upstream::CancellationToken::clone(
            &worker_tokens[worker_idx],
        ));
        worker_req.trace_id = TraceId::new();
        worker_req.race_cancelled = true;

        let ctx = ProxyRaceContext {
            pipeline: pipeline.clone(),
            combo: combo.clone(),
            target: target.clone(),
            proxy_id,
            winner: Arc::clone(&winner),
            last_err: Arc::clone(&last_err),
            running: Arc::clone(&running),
            all_done: Arc::clone(&all_done),
            token: worker_tokens[worker_idx].clone(),
            overall_attempt,
            num_workers: num_workers as u8,
        };

        set.spawn(execute_proxy_worker(worker_req, ctx));
    }

    let default_err = CoreError::NoHealthyTargets(combo.id.0);

    match crate::racing::wait_for_race_winner(crate::racing::RaceWaitHandle {
        winner,
        running,
        all_done,
        worker_tokens,
        last_err,
        set,
        abort_grace_ms: pipeline.config.racing.abort_grace_ms,
        default_err,
    })
    .await
    {
        Ok((result, win_proxy_id)) if result.error.is_none() => {
            handle_proxy_race_winner(pipeline, target, result, win_proxy_id)
        }
        Ok((result, _)) => result,
        Err(err) => PipelineResult {
            status_code: err.http_status(),
            error: Some(err),
            final_response: None,
            attempts: overall_attempt,
            usage_tuple: None,
        },
    }
}

fn build_proxy_race_sink(
    original_sink: Option<&crate::race_sink::StreamSink>,
    num_workers: usize,
) -> (
    Arc<crate::race_sink::RaceSink>,
    Vec<openproxy_adapters::upstream::CancellationToken>,
    bool,
) {
    match original_sink {
        Some(crate::race_sink::StreamSink::Direct(tx)) => {
            let (sink, tokens) = crate::race_sink::RaceSink::new(tx.clone(), num_workers);
            (sink, tokens, false)
        }
        Some(crate::race_sink::StreamSink::Discard) | None => {
            // Preserve `Discard`/`None` on worker requests so `stream_outcomes`
            // materializes `final_response` for non-streaming callers without
            // routing chunks into a closed dummy MPSC channel.
            let (sink, tokens) = crate::race_sink::RaceSink::new_discard(num_workers);
            (sink, tokens, true)
        }
        Some(crate::race_sink::StreamSink::Race(_)) => {
            tracing::warn!("run_proxy_race: nested race stream sink, using discard race sink");
            let (sink, tokens) = crate::race_sink::RaceSink::new_discard(num_workers);
            (sink, tokens, false)
        }
    }
}

#[cfg(test)]
mod tests {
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
                let _ =
                    tokio::time::timeout(std::time::Duration::from_secs(3), sock.read(&mut drain))
                        .await;
                slow_cancelled_clone.store(true, Ordering::Release);
            }
        });

        let (_pool, conn_arc, _path) = crate::test_utils::fresh_pool();
        let caller = crate::test_utils::seed_test_api_key(&conn_arc.lock());
        let master_key =
            Arc::new(openproxy_db::secrets::MasterKey::generate().expect("master key"));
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
}
