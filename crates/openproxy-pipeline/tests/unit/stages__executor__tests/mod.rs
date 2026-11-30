mod midstream;
mod multi_account;
mod rotation;

use super::helpers::{is_max_request_timeout, should_skip_preventive_target};
use openproxy_types::{CancelReason, CoreError};

#[test]
fn test_is_max_request_timeout() {
    let total_timeout = CoreError::UpstreamTimeout {
        phase: "total".to_string(),
        ms: 30000,
    };
    assert!(is_max_request_timeout(&total_timeout));

    let total_ms_timeout = CoreError::UpstreamTimeout {
        phase: "total_ms".to_string(),
        ms: 30000,
    };
    assert!(is_max_request_timeout(&total_ms_timeout));

    let headers_timeout = CoreError::UpstreamTimeout {
        phase: "headers".to_string(),
        ms: 5000,
    };
    assert!(!is_max_request_timeout(&headers_timeout));

    let watchdog = CoreError::Cancelled(CancelReason::WatchdogTimeout);
    assert!(is_max_request_timeout(&watchdog));

    let client_disc = CoreError::Cancelled(CancelReason::ClientDisconnected);
    assert!(!is_max_request_timeout(&client_disc));

    let gateway_timeout = CoreError::upstream(
        504,
        "openai",
        "gpt-4o",
        "gateway timeout while waiting for total response",
    );
    assert!(is_max_request_timeout(&gateway_timeout));

    let internal_error = CoreError::upstream(500, "openai", "gpt-4o", "internal server error");
    assert!(!is_max_request_timeout(&internal_error));
}

#[test]
fn test_should_skip_preventive_target_disabled_cooldown() {
    use openproxy_types::combos::{Combo, ComboTarget, PriorityMode, Strategy};
    use openproxy_types::config::CooldownMode;

    use openproxy_types::{ComboId, ComboTargetId};

    let limiter = crate::predictive_rate_limit::PredictiveRateLimiter::new();

    let mut combo = Combo {
        id: ComboId(1),
        name: "test".into(),
        strategy: Strategy::Priority,
        race_size: 1,
        preventive_rate_limit: true,
        created_at: "now".into(),
        context_window: None,
        priority_mode: PriorityMode::Strict,
        cooldown_mode: CooldownMode::Flat,
        cooldown_base_secs: Some(60),
        cooldown_max_secs: None,
        cooldown_factor: None,
        lkgp_exploration_rate: None,
        selection_window_secs: None,
        ..Default::default()
    };

    let target_a = crate::context::ResolvedTarget {
        target: ComboTarget {
            id: ComboTargetId(1),
            combo_id: ComboId(1),
            provider_id: openproxy_types::ProviderId("openai".into()),
            account_id: Some(openproxy_types::AccountId(1)),
            priority_order: 1,
            weight: 1,
            ..Default::default()
        },
        model: openproxy_types::models::Model {
            row_id: openproxy_types::ModelRowId(1),
            provider_id: openproxy_types::ProviderId("openai".into()),
            model_id: "gpt-4o".into(),
            ..Default::default()
        },
        api_key: "key1".into(),
        ..Default::default()
    };

    let target_b = crate::context::ResolvedTarget {
        target: ComboTarget {
            id: ComboTargetId(2),
            account_id: Some(openproxy_types::AccountId(2)),
            ..target_a.target.clone()
        },
        model: target_a.model.clone(),
        api_key: "key2".into(),
        api_key_label: None,
        custom_meta: None,
    };

    let now_ms = crate::predictive_rate_limit::PredictiveRateLimiter::now_ms();
    let key_a =
        crate::predictive_rate_limit::PredictiveRateLimiter::compute_target_key(&target_a.target);

    // Saturate target A
    limiter.report_rate_limited_key(key_a, Some(60), now_ms);

    // When cooldown is enabled on target A and B is healthy -> should skip A
    assert!(should_skip_preventive_target(
        &limiter,
        true,
        &combo,
        &target_a,
        key_a,
        std::slice::from_ref(&target_b),
        now_ms,
    ));

    // When target A explicitly disables cooldown via cooldown_mode -> DO NOT skip A
    let mut target_a_none = target_a.clone();
    target_a_none.target.cooldown_mode = Some(CooldownMode::None);
    assert!(!should_skip_preventive_target(
        &limiter,
        true,
        &combo,
        &target_a_none,
        key_a,
        std::slice::from_ref(&target_b),
        now_ms,
    ));

    // When target A explicitly disables cooldown via cooldown_base_secs = 0 -> DO NOT skip A
    let mut target_a_base0 = target_a.clone();
    target_a_base0.target.cooldown_base_secs = Some(0);
    assert!(!should_skip_preventive_target(
        &limiter,
        true,
        &combo,
        &target_a_base0,
        key_a,
        std::slice::from_ref(&target_b),
        now_ms,
    ));

    // When combo disables cooldown -> DO NOT skip A
    combo.cooldown_mode = CooldownMode::None;
    assert!(!should_skip_preventive_target(
        &limiter,
        true,
        &combo,
        &target_a,
        key_a,
        std::slice::from_ref(&target_b),
        now_ms,
    ));

    // When target B is also saturated in limiter, but target B has cooldown disabled,
    // target A (cooldown enabled) CAN skip because target B is an available healthy fallback
    combo.cooldown_mode = CooldownMode::Flat;
    let key_b =
        crate::predictive_rate_limit::PredictiveRateLimiter::compute_target_key(&target_b.target);
    limiter.report_rate_limited_key(key_b, Some(60), now_ms);

    let mut target_b_disabled = target_b;
    target_b_disabled.target.cooldown_mode = Some(CooldownMode::None);
    assert!(should_skip_preventive_target(
        &limiter,
        true,
        &combo,
        &target_a,
        key_a,
        &[target_b_disabled],
        now_ms,
    ));
}

#[tokio::test(flavor = "multi_thread")]
async fn test_race_target_deduplication_skips_failed_race_targets_in_sequential_phase() {
    use crate::context::PipelineContext;
    use crate::stage::{PipelineChain, PipelineStageEnum};
    use crate::test_utils::{MockAdapter, fresh_pool, make_request};
    use openproxy_adapters::adapters::{AdapterFormat, ProviderAdapterEnum};
    use openproxy_types::TargetFormat;
    use openproxy_types::combos::{Combo, ComboTarget, PriorityMode, Strategy};
    use openproxy_types::ids::{ComboId, ComboTargetId, ModelId, ModelRowId, ProviderId};
    use openproxy_types::models::Model;

    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let count_t1 = Arc::new(AtomicUsize::new(0));
    let count_t2 = Arc::new(AtomicUsize::new(0));
    let count_t3 = Arc::new(AtomicUsize::new(0));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();

    let c1 = Arc::clone(&count_t1);
    let c2 = Arc::clone(&count_t2);
    let c3 = Arc::clone(&count_t3);

    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let c1 = Arc::clone(&c1);
            let c2 = Arc::clone(&c2);
            let c3 = Arc::clone(&c3);

            tokio::spawn(async move {
                let mut buf = Vec::with_capacity(1024);
                let mut chunk = [0u8; 512];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n")
                    && !buf.windows(2).any(|w| w == b"\n\n")
                {
                    let n = match socket.read(&mut chunk).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    buf.extend_from_slice(&chunk[..n]);
                }
                let header_end = buf
                    .windows(4)
                    .position(|w| w == b"\r\n\r\n")
                    .map(|p| p + 4)
                    .or_else(|| buf.windows(2).position(|w| w == b"\n\n").map(|p| p + 2))
                    .unwrap_or(buf.len());
                let req_text = String::from_utf8_lossy(&buf[..header_end]);
                let mut content_len = 0usize;
                for line in req_text.lines() {
                    if let Some((k, v)) = line.split_once(':')
                        && k.trim().eq_ignore_ascii_case("content-length")
                    {
                        content_len = v.trim().parse().unwrap_or(0);
                    }
                }
                let mut body_read = buf.len().saturating_sub(header_end);
                while body_read < content_len {
                    let n = match socket.read(&mut chunk).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    body_read += n;
                }

                let response = if req_text.contains("/t1") {
                    c1.fetch_add(1, Ordering::SeqCst);
                    "HTTP/1.1 500 Internal Server Error\r\ncontent-type: application/json\r\nconnection: close\r\n\r\n{\"error\":{\"message\":\"t1 failed\"}}"
                } else if req_text.contains("/t2") {
                    c2.fetch_add(1, Ordering::SeqCst);
                    "HTTP/1.1 500 Internal Server Error\r\ncontent-type: application/json\r\nconnection: close\r\n\r\n{\"error\":{\"message\":\"t2 failed\"}}"
                } else if req_text.contains("/t3") {
                    c3.fetch_add(1, Ordering::SeqCst);
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\ndata: {\"id\":\"resp3\",\"object\":\"chat.completion.chunk\",\"created\":100,\"model\":\"m3\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"winner\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n"
                } else {
                    "HTTP/1.1 404 Not Found\r\nconnection: close\r\n\r\n"
                };

                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.flush().await;
                let _ = socket.shutdown().await;
            });
        }
    });

    let (_pool, conn_arc, _path) = fresh_pool();
    let caller = crate::test_utils::seed_test_api_key(&conn_arc.lock());
    let master_key = Arc::new(openproxy_db::secrets::MasterKey::generate().unwrap());

    let mk_mock = |id: &str, path: &str| {
        ProviderAdapterEnum::Mock(Box::new(MockAdapter::new(
            id,
            &format!("http://127.0.0.1:{port}{path}"),
            AdapterFormat::Openai,
        )))
    };

    let mut cfg = crate::test_utils::test_config(Arc::clone(&master_key));
    cfg.adapters = Arc::new(vec![
        mk_mock("prov-1", "/t1"),
        mk_mock("prov-2", "/t2"),
        mk_mock("prov-3", "/t3"),
    ]);
    cfg.racing.max_race_size = 2;

    let pipeline = crate::Pipeline::new(conn_arc, cfg);

    let combo = Combo {
        id: ComboId(1),
        name: "test_race_dedup".into(),
        strategy: Strategy::Priority,
        race_size: 2,
        preventive_rate_limit: false,
        created_at: "now".into(),
        context_window: None,
        priority_mode: PriorityMode::Strict,
        cooldown_mode: openproxy_types::config::CooldownMode::None,
        cooldown_base_secs: None,
        cooldown_max_secs: None,
        cooldown_factor: None,
        lkgp_exploration_rate: None,
        selection_window_secs: None,
        ..Default::default()
    };

    let mk_target = |tid: i64, prov: &str, prio: i32| crate::context::ResolvedTarget {
        target: ComboTarget {
            id: ComboTargetId(tid),
            combo_id: ComboId(1),
            provider_id: ProviderId::new(prov),
            priority_order: prio,
            weight: 1,
            ..Default::default()
        },
        model: Model {
            row_id: ModelRowId(tid),
            provider_id: ProviderId::new(prov),
            model_id: ModelId::new("test-model"),
            target_format: TargetFormat::Openai,
            ..Default::default()
        },
        api_key: "sk-test".into(),
        ..Default::default()
    };

    let targets = vec![
        mk_target(101, "prov-1", 1),
        mk_target(102, "prov-2", 2),
        mk_target(103, "prov-3", 3),
    ];

    let (mut req, _rx) = make_request(ComboId(1));
    req.api_key_id = Some(caller);
    let (tx_direct, _rx_direct) = tokio::sync::mpsc::channel(16);
    req.stream_sink = Some(crate::race_sink::StreamSink::direct(tx_direct));

    let mut ctx = PipelineContext::new(req, pipeline);
    ctx.combo = Some(combo);
    ctx.targets = targets;

    let chain = PipelineChain::new(vec![PipelineStageEnum::UpstreamExecutor(
        super::UpstreamExecutorStage,
    )]);
    let result = chain
        .execute_nested(&mut ctx)
        .await
        .expect("pipeline execute");

    assert_eq!(result.status_code, 200);
    assert!(result.error.is_none());

    // Crucial race deduplication assertions:
    assert_eq!(
        count_t1.load(Ordering::SeqCst),
        1,
        "Target 1 must not be retried sequentially"
    );
    assert_eq!(
        count_t2.load(Ordering::SeqCst),
        1,
        "Target 2 must not be retried sequentially"
    );
    assert_eq!(
        count_t3.load(Ordering::SeqCst),
        1,
        "Target 3 must execute and succeed in sequential phase"
    );
}

#[tokio::test]
async fn test_adversarial_single_target_combo_bypasses_race() {
    use openproxy_types::combos::{Combo, ComboTarget, PriorityMode, Strategy};
    use openproxy_types::config::CooldownMode;

    use openproxy_types::{ComboId, ComboTargetId, ModelRowId, ProviderId};

    let (_pool, conn_arc, _path) = crate::test_utils::fresh_pool();
    let master_key = std::sync::Arc::new(openproxy_db::secrets::MasterKey::generate().unwrap());
    let pipeline = crate::Pipeline::new(conn_arc, crate::test_utils::test_config(master_key));

    let combo = Combo {
        id: ComboId(300),
        name: "single_target".into(),
        strategy: Strategy::Priority,
        race_size: 1,
        preventive_rate_limit: false,
        created_at: "now".into(),
        context_window: None,
        priority_mode: PriorityMode::Strict,
        cooldown_mode: CooldownMode::None,
        cooldown_base_secs: None,
        cooldown_max_secs: None,
        cooldown_factor: None,
        lkgp_exploration_rate: None,
        selection_window_secs: None,
        ..Default::default()
    };

    let single_target = crate::context::ResolvedTarget {
        target: ComboTarget {
            id: ComboTargetId(1),
            combo_id: ComboId(300),
            provider_id: ProviderId::new("openai"),
            account_id: Some(openproxy_types::AccountId(1)),
            model_row_id: Some(ModelRowId(1)),
            priority_order: 1,
            weight: 1,
            ..Default::default()
        },
        model: openproxy_types::models::Model {
            row_id: ModelRowId(1),
            provider_id: ProviderId::new("openai"),
            model_id: "gpt-4o".into(),
            ..Default::default()
        },
        api_key: "key-1".into(),
        ..Default::default()
    };

    let to_run = vec![single_target];
    let (req, _rx) = crate::test_utils::make_request(ComboId(300));
    let mut ctx = crate::context::PipelineContext::new(req, pipeline);

    let outcome = super::race::try_initial_race(&mut ctx, &combo, &to_run, 1).await;
    assert!(
        outcome.is_none(),
        "Race must be bypassed for race_size <= 1"
    );

    let evaluated = super::evaluate_initial_race(&mut ctx, &combo, &to_run, 1).await;
    match evaluated {
        super::InitialRaceOutcome::Exhausted {
            last_result,
            failed_targets,
            failed_models,
        } => {
            assert!(last_result.is_none());
            assert!(failed_targets.is_empty());
            assert!(failed_models.is_empty());
        }
        super::InitialRaceOutcome::Finished(_) => panic!("Expected Exhausted with empty sets"),
    }
}

#[tokio::test]
async fn test_adversarial_race_winner_returns_empty_failure_sets() {
    use crate::test_utils::{MockAdapter, fresh_pool, make_request};
    use openproxy_adapters::adapters::{AdapterFormat, ProviderAdapterEnum};
    use openproxy_types::TargetFormat;
    use openproxy_types::combos::{Combo, ComboTarget, PriorityMode, Strategy};
    use openproxy_types::ids::{ComboId, ComboTargetId, ModelId, ModelRowId, ProviderId};
    use openproxy_types::models::Model;

    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();

    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 1024];
                let _ = socket.read(&mut buf).await;
                let response = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\ndata: {\"id\":\"w1\",\"object\":\"chat.completion.chunk\",\"created\":100,\"model\":\"m1\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"winner\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.flush().await;
                let _ = socket.shutdown().await;
            });
        }
    });

    let (_pool, conn_arc, _path) = fresh_pool();
    let caller = crate::test_utils::seed_test_api_key(&conn_arc.lock());
    let master_key = Arc::new(openproxy_db::secrets::MasterKey::generate().unwrap());
    let mut cfg = crate::test_utils::test_config(Arc::clone(&master_key));
    cfg.adapters = Arc::new(vec![
        ProviderAdapterEnum::Mock(Box::new(MockAdapter::new(
            "prov-w1",
            &format!("http://127.0.0.1:{port}/w1"),
            AdapterFormat::Openai,
        ))),
        ProviderAdapterEnum::Mock(Box::new(MockAdapter::new(
            "prov-w2",
            &format!("http://127.0.0.1:{port}/w2"),
            AdapterFormat::Openai,
        ))),
    ]);
    cfg.racing.max_race_size = 2;
    let pipeline = crate::Pipeline::new(conn_arc, cfg);

    let combo = Combo {
        id: ComboId(400),
        name: "test_winner".into(),
        strategy: Strategy::Priority,
        race_size: 2,
        preventive_rate_limit: false,
        created_at: "now".into(),
        context_window: None,
        priority_mode: PriorityMode::Strict,
        cooldown_mode: openproxy_types::config::CooldownMode::None,
        cooldown_base_secs: None,
        cooldown_max_secs: None,
        cooldown_factor: None,
        lkgp_exploration_rate: None,
        selection_window_secs: None,
        ..Default::default()
    };

    let mk_target = |tid: i64, prov: &str| crate::context::ResolvedTarget {
        target: ComboTarget {
            id: ComboTargetId(tid),
            combo_id: ComboId(400),
            provider_id: ProviderId::new(prov),
            model_row_id: Some(ModelRowId(tid)),
            priority_order: tid as i32,
            weight: 1,
            ..Default::default()
        },
        model: Model {
            row_id: ModelRowId(tid),
            provider_id: ProviderId::new(prov),
            model_id: ModelId::new("test-model"),
            target_format: TargetFormat::Openai,
            ..Default::default()
        },
        api_key: "sk-test".into(),
        ..Default::default()
    };

    let targets = vec![mk_target(401, "prov-w1"), mk_target(402, "prov-w2")];
    let (mut req, _rx) = make_request(ComboId(400));
    req.api_key_id = Some(caller);
    let (tx_direct, _rx_direct) = tokio::sync::mpsc::channel(16);
    req.stream_sink = Some(crate::race_sink::StreamSink::direct(tx_direct));

    let outcome = crate::racing::run_race(&pipeline, req, &combo, targets, 2).await;
    assert!(outcome.result.error.is_none(), "Race should succeed");
    assert!(
        outcome.failed_targets.is_empty(),
        "Winner must produce zero failed_targets"
    );
    assert!(
        outcome.failed_models.is_empty(),
        "Winner must produce zero failed_models"
    );
}

#[tokio::test]
async fn upstreamy_uses_normal_retries_for_http_502_without_private_header() {
    use crate::context::{PipelineContext, ResolvedTarget};
    use crate::stage::{PipelineChain, PipelineStageEnum};
    use crate::test_utils::{MockAdapter, fresh_pool, make_request};
    use openproxy_adapters::adapters::{AdapterFormat, ProviderAdapterEnum};
    use openproxy_types::combos::{Combo, ComboTarget};
    use openproxy_types::models::Model;
    use openproxy_types::{ComboId, ComboTargetId, ModelRowId, ProviderId, TargetFormat};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    for (streaming, first_status, next_status, expected_hits, expected_status) in [
        (false, 502, 200, 2, 200),
        (true, 502, 200, 2, 200),
        (false, 502, 502, 3, 502),
        (true, 502, 502, 3, 502),
        (false, 429, 200, 1, 429),
        (true, 429, 200, 1, 429),
        (false, 503, 200, 1, 429),
        (false, 400, 200, 1, 400),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let server_hits = Arc::clone(&hits);
        let server = tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let mut bytes = Vec::new();
                let mut block = [0; 1024];
                let Some(header_end) = (loop {
                    match socket.read(&mut block).await {
                        Ok(n) if n > 0 => bytes.extend_from_slice(&block[..n]),
                        _ => break None,
                    }
                    if let Some(i) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                        break Some(i + 4);
                    }
                }) else {
                    continue;
                };
                let headers = String::from_utf8_lossy(&bytes[..header_end]);
                let content_len = headers
                    .lines()
                    .filter_map(|l| l.split_once(':'))
                    .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                    .and_then(|(_, v)| v.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                let remainder = content_len.saturating_sub(bytes.len() - header_end);
                if socket.read_exact(&mut vec![0; remainder]).await.is_err() {
                    continue;
                }
                let n = server_hits.fetch_add(1, Ordering::SeqCst);
                let status = if n == 0 { first_status } else { next_status };
                let (content_type, body) = match (status, streaming) {
                    (200, true) => (
                        "text/event-stream",
                        "data: {\"id\":\"ok\",\"object\":\"chat.completion.chunk\",\"created\":100,\"model\":\"test-model\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
                    ),
                    (200, false) => (
                        "application/json",
                        r#"{"id":"ok","object":"chat.completion","created":100,"model":"test-model","choices":[{"index":0,"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1,"total_tokens":2}}"#,
                    ),
                    _ => ("text/plain", "upstream unavailable"),
                };
                let response = format!(
                    "HTTP/1.1 {status} Test\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.shutdown().await;
            }
        });

        let (_pool, conn, _path) = fresh_pool();
        let caller = crate::test_utils::seed_test_api_key(&conn.lock());
        let mut cfg = crate::test_utils::test_config(Arc::new(
            openproxy_db::secrets::MasterKey::generate().unwrap(),
        ));
        cfg.adapters = Arc::new(vec![ProviderAdapterEnum::Mock(Box::new(MockAdapter::new(
            "upstreamy",
            &format!("http://{addr}/upstreamy"),
            AdapterFormat::Openai,
        )))]);
        cfg.retries.max_attempts = 3;
        cfg.retries.backoff_base_ms = 5;
        cfg.retries.backoff_jitter_pct = 0;
        let pipeline = crate::Pipeline::new(conn, cfg);
        let mk_target = |id, provider| ResolvedTarget {
            target: ComboTarget {
                id: ComboTargetId(id),
                combo_id: ComboId(-1),
                provider_id: ProviderId::new(provider),
                ..Default::default()
            },
            model: Model {
                row_id: ModelRowId(id),
                provider_id: ProviderId::new(provider),
                model_id: "test-model".into(),
                target_format: TargetFormat::Openai,
                ..Default::default()
            },
            api_key: "sk-test".into(),
            ..Default::default()
        };
        let (mut req, _rx) = make_request(ComboId(-1));
        req.api_key_id = Some(caller);
        if !streaming {
            req.stream_sink = None;
        }
        let mut ctx = PipelineContext::new(req, pipeline);
        ctx.combo = Some(Combo {
            id: ComboId(-1),
            race_size: 1,
            ..Default::default()
        });
        ctx.targets = vec![mk_target(101, "upstreamy")];
        let chain = PipelineChain::new(vec![PipelineStageEnum::UpstreamExecutor(
            super::UpstreamExecutorStage,
        )]);
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            chain.execute_nested(&mut ctx),
        )
        .await
        .expect("retry sequence must finish")
        .expect("executor result");
        assert_eq!(
            result.status_code,
            expected_status,
            "streaming={streaming} first={first_status} next={next_status} error={:?} hits={}",
            result.error,
            hits.load(Ordering::SeqCst)
        );
        assert_eq!(hits.load(Ordering::SeqCst), expected_hits);
        server.abort();
    }
}
