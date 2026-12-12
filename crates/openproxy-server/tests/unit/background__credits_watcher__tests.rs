//! Unit tests for the watcher's pure planning helpers: the bootstrap origin
//! (timestamp of the first block a fresh cursor must replay) and the bounded
//! per-tick scan window.
//!
//! Kept in a submodule so the production source stays under the file-size
//! budget. The real tick — scan → decode → matcher → ledger → cursor — is
//! exercised end-to-end against the mock JSON-RPC node in
//! `tests/e2e_suite/watcher_tests.rs`; these tests only pin the arithmetic
//! that decides which blocks are looked at.

use super::logs::parse_quantity;
use super::*;
use openproxy_core::credits::orders::PAYMENT_WINDOW_SECS;

#[test]
fn bootstrap_target_comes_from_the_oldest_unsettled_order() {
    let now = 1_700_000_000;
    // No unsettled order: the configured window + grace + margin is the
    // bound (a buyer cannot pay an order that does not exist yet).
    assert_eq!(
        bootstrap_target_ts(now, PAYMENT_WINDOW_SECS, None),
        now - PAYMENT_WINDOW_SECS - CONFIRMATION_GRACE_SECS - BOOTSTRAP_TIME_MARGIN_SECS
    );
    // A 24-hour window is honoured, not silently 15 minutes.
    assert_eq!(
        bootstrap_target_ts(now, 86_400, None),
        now - 86_400 - CONFIRMATION_GRACE_SECS - BOOTSTRAP_TIME_MARGIN_SECS
    );
    // An order unsettled for DAYS wins over the window: a payment made in
    // that order's own window carries a block timestamp from days ago, even
    // though the order expired long before this boot. Ignoring it (the old
    // "still payable NOW" filter) is the lost-payment bug.
    let three_days = 3 * 24 * 60 * 60;
    assert_eq!(
        bootstrap_target_ts(now, PAYMENT_WINDOW_SECS, Some(now - three_days)),
        now - three_days - BOOTSTRAP_TIME_MARGIN_SECS
    );
    // An order unsettled for a QUARTER still wins: there is no age clamp on
    // the origin, so an on-time deposit older than any fixed horizon keeps its
    // timestamp target instead of being silently dropped.
    let a_quarter = 100 * 24 * 60 * 60;
    assert_eq!(
        bootstrap_target_ts(now, PAYMENT_WINDOW_SECS, Some(now - a_quarter)),
        now - a_quarter - BOOTSTRAP_TIME_MARGIN_SECS
    );
    // Never before genesis, even with a degenerate window/clock.
    assert_eq!(bootstrap_target_ts(0, 900, Some(0)), 0);
    assert_eq!(bootstrap_target_ts(0, 0, None), 0);
}

#[test]
fn first_boot_scans_from_the_bootstrap_block() {
    // Oldest unsettled order created around block 70_910 (~3 days before
    // the head): the first bounded chunk starts there, not "from now" and
    // not from genesis.
    assert_eq!(scan_window(0, 200_000, 70_910, 500), Some((70_910, 71_409)));
    // A finality head behind the origin scans only the head: no block at or
    // below it can carry that payment yet, and the cursor gets pinned so
    // the following ticks stay incremental.
    assert_eq!(scan_window(0, 100, 70_910, 500), Some((100, 100)));
    // Origin at genesis.
    assert_eq!(scan_window(0, 50, 0, 500), Some((0, 50)));
    // Head 0 (empty chain view) scans only block 0.
    assert_eq!(scan_window(0, 0, 0, 500), Some((0, 0)));
}

#[test]
fn an_ancient_bootstrap_origin_is_walked_in_bounded_chunks() {
    // The origin may be months behind the head (an `expired` order still owed
    // an on-time payment). No horizon clamp exists to drop it; the first
    // request is still ONE bounded chunk and the cursor advances chunk by
    // chunk on the following ticks.
    assert_eq!(
        scan_window(0, 4_000_000, 4_900, 500),
        Some((4_900, 5_399)),
        "old origin is scanned from the origin itself, never moved forward"
    );
    assert_eq!(scan_window(5_399, 4_000_000, 0, 500), Some((5_400, 5_899)));
}

#[test]
fn incremental_scan_is_one_bounded_chunk() {
    assert_eq!(scan_window(4600, 5000, 0, 500), Some((4601, 5000)));
    assert_eq!(scan_window(100, 10_000, 0, 500), Some((101, 600)));
    // The chunk is the provider's cap: a node that rejects >10 blocks gets
    // windows of 10, never a range it will refuse.
    assert_eq!(scan_window(100, 10_000, 0, 10), Some((101, 110)));
    assert_eq!(
        scan_window(0, 5, 0, 0),
        Some((0, 0)),
        "a zero chunk clamps to 1"
    );
    assert_eq!(
        scan_window(5000, 5000, 0, 500),
        None,
        "covered head scans nothing"
    );
    assert_eq!(scan_window(5001, 5000, 0, 500), None, "head behind cursor");
}

#[test]
fn parse_quantity_stays_strict_for_rpc_quantities() {
    assert_eq!(parse_quantity("0x0").unwrap(), 0);
    assert_eq!(parse_quantity("0x10").unwrap(), 16);
    assert_eq!(parse_quantity("0x8a2f").unwrap(), 35375);
    assert!(parse_quantity("zz").is_err());
    assert!(parse_quantity("16").is_err(), "JSON numbers are rejected");
    assert!(parse_quantity("0x").is_err(), "empty quantity");
}

#[test]
fn corroborated_chunk_cap_and_peer_budget_are_aligned() {
    const { assert!(MAX_CORROBORATED_BLOCK_CHUNK <= 10) };
    assert!(corroboration::RPC_PEER_CORROBORATION_BUDGET >= RPC_CHUNK_BUDGET);
}

async fn spawn_mock_rpc(head: i64) -> (String, tokio::task::JoinHandle<()>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock rpc");
    let addr = listener.local_addr().expect("local addr");
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let Ok(n) = sock.read(&mut buf).await else {
                    return;
                };
                let req = String::from_utf8_lossy(&buf[..n]);
                let body_str = req.split("\r\n\r\n").nth(1).unwrap_or("");
                let parsed: serde_json::Value =
                    serde_json::from_str(body_str).unwrap_or(serde_json::Value::Null);
                let method = parsed.get("method").and_then(|v| v.as_str()).unwrap_or("");
                let params = parsed.get("params").and_then(|v| v.as_array());
                let result = match method {
                    "eth_chainId" => serde_json::json!("0x2105"),
                    "eth_getBlockByNumber" => {
                        let tag = params
                            .and_then(|p| p.first())
                            .and_then(|v| v.as_str())
                            .unwrap_or("finalized");
                        let num = if tag == "safe" || tag == "finalized" {
                            head
                        } else {
                            parse_quantity(tag).unwrap_or(head)
                        };
                        let parent_num = num.saturating_sub(1);
                        let hash = format!("0x{num:064x}");
                        let parent_hash = format!("0x{parent_num:064x}");
                        serde_json::json!({
                            "number": format!("0x{num:x}"),
                            "hash": hash,
                            "parentHash": parent_hash,
                            "timestamp": format!("0x{:x}", 1_700_000_000i64 + num),
                        })
                    }
                    "eth_getLogs" => serde_json::json!([]),
                    _ => serde_json::Value::Null,
                };
                let resp_body = serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "result": result,
                })
                .to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_body.len(),
                    resp_body
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });
    (format!("http://{addr}"), handle)
}

#[tokio::test]
async fn healthy_rpc_behind_cursor_returns_ok_without_error() {
    let pool = Arc::new(
        openproxy_db::DbPool::test_pool_with_prefix("cw-behind-cursor").expect("open pool"),
    );
    let master_key = Arc::new(openproxy_db::MasterKey::generate().expect("key"));
    let master_for_init = Arc::clone(&master_key);
    let cursor_hash = format!("0x{:064x}", 10i64);
    pool.spawn_write(move |w| {
        openproxy_core::credits::matcher::apply_payments_and_checkpoint(
            w,
            &master_for_init,
            &[],
            0,
            (0, None),
            (10, &cursor_hash),
        )
        .map(|_| ())
    })
    .await
    .expect("set cursor");

    let (rpc_url, server) = spawn_mock_rpc(9).await;
    let cfg: CreditsConfig = serde_json::from_value(serde_json::json!({
        "rpc_url": rpc_url,
        "usdc_address": "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913",
        "collector_address": "0x1111111111111111111111111111111111111111",
    }))
    .expect("valid config");

    let svc = CreditsWatcherService {
        db_pool: pool,
        config: cfg,
        master_key,
        upstream_client: openproxy_adapters::upstream::UpstreamClient::new(),
    };
    let report = svc.tick().await.expect("behind-cursor RPC must return Ok");
    assert_eq!(report.from_block, 10);
    assert_eq!(report.to_block, 10);
    assert_eq!(report.backlog_blocks, 0);
    server.abort();
}

#[tokio::test]
async fn corroboration_behind_head_clamps_to_peer_head_without_error() {
    let pool =
        Arc::new(openproxy_db::DbPool::test_pool_with_prefix("cw-clamp-peer").expect("open pool"));
    let master_key = Arc::new(openproxy_db::MasterKey::generate().expect("key"));
    let master_for_init = Arc::clone(&master_key);
    let cursor_hash = format!("0x{:064x}", 10i64);
    pool.spawn_write(move |w| {
        openproxy_core::credits::matcher::apply_payments_and_checkpoint(
            w,
            &master_for_init,
            &[],
            0,
            (0, None),
            (10, &cursor_hash),
        )
        .map(|_| ())
    })
    .await
    .expect("set cursor");

    let (primary_url, s1) = spawn_mock_rpc(15).await;
    let (peer_url, s2) = spawn_mock_rpc(12).await;
    let cfg: CreditsConfig = serde_json::from_value(serde_json::json!({
        "rpc_url": primary_url,
        "rpc_fallbacks": [{ "url": peer_url, "max_block_chunk": 10 }],
        "usdc_address": "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913",
        "collector_address": "0x1111111111111111111111111111111111111111",
    }))
    .expect("valid config");

    let svc = CreditsWatcherService {
        db_pool: pool,
        config: cfg,
        master_key,
        upstream_client: openproxy_adapters::upstream::UpstreamClient::new(),
    };
    let report = svc
        .tick()
        .await
        .expect("clamped corroboration must return Ok");
    assert_eq!(report.from_block, 11);
    assert_eq!(report.to_block, 12);
    s1.abort();
    s2.abort();
}

#[tokio::test]
async fn corroboration_chunk_too_large_shrinks_chunk_and_completes() {
    let pool = Arc::new(
        openproxy_db::DbPool::test_pool_with_prefix("cw-chunk-too-large").expect("open pool"),
    );
    let master_key = Arc::new(openproxy_db::MasterKey::generate().expect("key"));
    let master_for_init = Arc::clone(&master_key);
    let cursor_hash = format!("0x{:064x}", 10i64);
    pool.spawn_write(move |w| {
        openproxy_core::credits::matcher::apply_payments_and_checkpoint(
            w,
            &master_for_init,
            &[],
            0,
            (0, None),
            (10, &cursor_hash),
        )
        .map(|_| ())
    })
    .await
    .expect("set cursor");

    let (primary_url, s1) = spawn_mock_rpc(18).await;
    let (peer_url, s2) = spawn_mock_rpc(18).await;
    // Primary attempts span 8 (11..=18), peer only allows max_block_chunk 4 -> ChunkTooLarge -> shrinks to 4.
    let cfg: CreditsConfig = serde_json::from_value(serde_json::json!({
        "rpc_url": primary_url,
        "max_block_chunk": 100,
        "rpc_fallbacks": [{ "url": peer_url, "max_block_chunk": 4 }],
        "usdc_address": "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913",
        "collector_address": "0x1111111111111111111111111111111111111111",
    }))
    .expect("valid config");

    let svc = CreditsWatcherService {
        db_pool: pool,
        config: cfg,
        master_key,
        upstream_client: openproxy_adapters::upstream::UpstreamClient::new(),
    };
    let report = svc
        .tick()
        .await
        .expect("ChunkTooLarge must shrink chunk and corroborate cleanly");
    assert_eq!(report.from_block, 11);
    assert_eq!(report.to_block, 18);
    s1.abort();
    s2.abort();
}

#[tokio::test]
async fn behind_cursor_does_not_mask_failed_primary_or_excessive_lag() {
    // Case 1: primary fails while fallback is slightly behind cursor -> must return Err.
    let pool = Arc::new(
        openproxy_db::DbPool::test_pool_with_prefix("cw-behind-with-err").expect("open pool"),
    );
    let master_key = Arc::new(openproxy_db::MasterKey::generate().expect("key"));
    let master_for_init = Arc::clone(&master_key);
    let cursor_hash = format!("0x{:064x}", 10i64);
    pool.spawn_write(move |w| {
        openproxy_core::credits::matcher::apply_payments_and_checkpoint(
            w,
            &master_for_init,
            &[],
            0,
            (0, None),
            (10, &cursor_hash),
        )
        .map(|_| ())
    })
    .await
    .expect("set cursor");

    let (behind_url, s_behind) = spawn_mock_rpc(9).await;
    let cfg: CreditsConfig = serde_json::from_value(serde_json::json!({
        "rpc_url": "http://127.0.0.1:1",
        "rpc_fallbacks": [{ "url": behind_url, "max_block_chunk": 10 }],
        "usdc_address": "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913",
        "collector_address": "0x1111111111111111111111111111111111111111",
    }))
    .expect("valid config");

    let svc = CreditsWatcherService {
        db_pool: pool,
        config: cfg,
        master_key,
        upstream_client: openproxy_adapters::upstream::UpstreamClient::new(),
    };
    assert!(
        svc.tick().await.is_err(),
        "behind-cursor fallback must not silence a failing primary endpoint"
    );
    s_behind.abort();

    // Case 2: single endpoint lagging > MAX_NORMAL_FINALITY_LAG (1000) behind cursor -> must return Err.
    let pool2 = Arc::new(
        openproxy_db::DbPool::test_pool_with_prefix("cw-behind-excessive").expect("open pool"),
    );
    let master_key2 = Arc::new(openproxy_db::MasterKey::generate().expect("key"));
    let master_for_init2 = Arc::clone(&master_key2);
    let cursor_hash2 = format!("0x{:064x}", 2_000i64);
    pool2
        .spawn_write(move |w| {
            openproxy_core::credits::matcher::apply_payments_and_checkpoint(
                w,
                &master_for_init2,
                &[],
                0,
                (0, None),
                (2_000, &cursor_hash2),
            )
            .map(|_| ())
        })
        .await
        .expect("set cursor 2000");

    let (stale_url, s_stale) = spawn_mock_rpc(500).await;
    let cfg2: CreditsConfig = serde_json::from_value(serde_json::json!({
        "rpc_url": stale_url,
        "usdc_address": "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913",
        "collector_address": "0x1111111111111111111111111111111111111111",
    }))
    .expect("valid config");

    let svc2 = CreditsWatcherService {
        db_pool: pool2,
        config: cfg2,
        master_key: master_key2,
        upstream_client: openproxy_adapters::upstream::UpstreamClient::new(),
    };
    assert!(
        svc2.tick().await.is_err(),
        "endpoint lagging more than MAX_NORMAL_FINALITY_LAG must return Err"
    );
    s_stale.abort();
}
