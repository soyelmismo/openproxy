use super::*;
use serde_json::json;

fn make_config(primary: &str, primary_chunk: u32, fallbacks: &[(&str, u32)]) -> CreditsConfig {
    let fb: Vec<_> = fallbacks
        .iter()
        .map(|(url, chunk)| json!({ "url": url, "max_block_chunk": chunk }))
        .collect();
    serde_json::from_value(json!({
        "rpc_url": primary,
        "max_block_chunk": primary_chunk,
        "rpc_fallbacks": fb,
        "usdc_address": "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913",
        "collector_address": "0x1111111111111111111111111111111111111111",
    }))
    .expect("valid CreditsConfig")
}

#[test]
fn deduplicates_five_sources_by_canonical_url_preserving_order() {
    let cfg = make_config(
        "  HTTPS://RPC1.Example.COM:443/  ",
        500,
        &[
            // Duplicate of primary with default port omitted and lowercase host.
            ("https://rpc1.example.com", 250),
            // Empty / whitespace-only entries are discarded.
            ("   ", 100),
            ("", 100),
            // Source #2
            ("http://RPC2.Example.com:80/v1/", 400),
            // Duplicate of source #2 without default port / trailing slash.
            ("http://rpc2.example.com/v1", 100),
            // Source #3 (non-default port stays distinct)
            ("http://rpc2.example.com:8545/v1", 300),
            // Source #4 (path case preserved)
            ("https://rpc4.example.com/v2/KeyAbC/", 200),
            // Source #5 (distinct path case)
            ("https://rpc4.example.com/v2/keyabc", 150),
        ],
    );
    let pool = RpcPool::new(&cfg);
    assert_eq!(pool.len(), 5);
    assert_eq!(pool.canonical_url(0), Some("https://rpc1.example.com"));
    assert_eq!(pool.canonical_url(1), Some("http://rpc2.example.com/v1"));
    assert_eq!(
        pool.canonical_url(2),
        Some("http://rpc2.example.com:8545/v1")
    );
    assert_eq!(
        pool.canonical_url(3),
        Some("https://rpc4.example.com/v2/KeyAbC")
    );
    assert_eq!(
        pool.canonical_url(4),
        Some("https://rpc4.example.com/v2/keyabc")
    );
    assert_eq!(pool.canonical_url(5), None);

    // Order and first-seen chunk caps are preserved.
    let now = Instant::now();
    assert_eq!(
        pool.ready_at(0, now),
        Some(("HTTPS://RPC1.Example.COM:443/".to_string(), 500))
    );
    assert_eq!(
        pool.ready_at(1, now),
        Some(("http://RPC2.Example.com:80/v1/".to_string(), 400))
    );
    assert_eq!(
        pool.ready_at(4, now),
        Some(("https://rpc4.example.com/v2/keyabc".to_string(), 150))
    );
}

#[test]
fn failover_rotation_and_exponential_backoff_capped_at_300s() {
    let cfg = make_config(
        "https://rpc-a.example.com",
        500,
        &[("https://rpc-b.example.com", 500)],
    );
    let mut pool = RpcPool::new(&cfg);
    let t0 = Instant::now();

    // Expected backoff sequence: 15, 30, 60, 120, 240, 300, 300.
    let expected_secs = [15u64, 30, 60, 120, 240, 300, 300];
    let mut now = t0;
    for secs in expected_secs {
        pool.failed_at(0, now);
        // Primary is cooling down while fallback remains immediately ready.
        assert!(pool.ready_at(0, now).is_none());
        assert!(pool.ready_at(1, now).is_some());
        // Still cooling down 1 second before expiry.
        assert!(
            pool.ready_at(0, now + Duration::from_secs(secs - 1))
                .is_none()
        );
        // Ready once cooldown expires.
        now += Duration::from_secs(secs);
        assert!(pool.ready_at(0, now).is_some());
    }
}

#[test]
fn limit_chunk_shrinks_and_succeeded_recovers_up_to_max_chunk() {
    let cfg = make_config("https://rpc-a.example.com", 500, &[]);
    let mut pool = RpcPool::new(&cfg);
    let now = Instant::now();

    assert_eq!(pool.ready_at(0, now).map(|(_, c)| c), Some(500));

    // Shrinking respects floor of 1 and never increases chunk.
    pool.limit_chunk(0, 100);
    assert_eq!(pool.ready_at(0, now).map(|(_, c)| c), Some(100));
    pool.limit_chunk(0, 300);
    assert_eq!(pool.ready_at(0, now).map(|(_, c)| c), Some(100));
    pool.limit_chunk(0, 0);
    assert_eq!(pool.ready_at(0, now).map(|(_, c)| c), Some(1));

    // Putting endpoint in cooldown then calling succeeded() clears cooldown and doubles chunk.
    pool.failed_at(0, now);
    assert!(pool.ready_at(0, now).is_none());
    pool.succeeded(0);
    assert_eq!(pool.ready_at(0, now).map(|(_, c)| c), Some(2));

    // Repeated successes double up to max_chunk (500) and clamp there.
    for expected in [4, 8, 16, 32, 64, 128, 256, 500, 500] {
        pool.succeeded(0);
        assert_eq!(pool.ready_at(0, now).map(|(_, c)| c), Some(expected));
    }
}

#[test]
fn safe_out_of_bounds_index_operations_do_not_panic() {
    let cfg = make_config("https://rpc-a.example.com", 500, &[]);
    let mut pool = RpcPool::new(&cfg);
    let now = Instant::now();

    assert!(pool.ready_at(99, now).is_none());
    assert!(pool.canonical_url(99).is_none());
    pool.limit_chunk(99, 10);
    pool.failed_at(99, now);
    pool.succeeded(99);
    assert_eq!(pool.len(), 1);
}

#[test]
fn distinguishes_log_range_limits_from_throttling() {
    assert!(is_log_range_limit("rpc eth_getLogs HTTP 413"));
    assert!(is_log_range_limit("rpc eth_getLogs explicit range limit"));
    assert!(!is_log_range_limit("rpc eth_getLogs HTTP 429"));
    assert!(!is_log_range_limit("rpc eth_getLogs timed out"));

    for msg in [
        "block range is too wide",
        "query returned more than 10000 results",
        "too many results requested",
        "Log response size exceeded",
        "response size exceeded limit",
    ] {
        assert!(
            is_provider_log_range_limit(&json!({"code": -32005, "message": msg})),
            "expected range limit for: {msg}"
        );
    }

    for payload in [
        json!({"code": 429, "message": "block range exceeded"}),
        json!({"code": -32005, "message": "Rate limit exceeded for block range"}),
        json!({"code": -32005, "message": "Too many requests in block range"}),
        json!({"code": -32005, "message": "compute units exceeded for block range"}),
        json!({"code": -32005, "message": "quota exceeded for too many results"}),
        json!({"code": -32000, "message": "execution reverted"}),
        json!({}),
    ] {
        assert!(
            !is_provider_log_range_limit(&payload),
            "must NOT classify as range limit: {payload}"
        );
    }
}

#[test]
fn rate_limit_failures_use_60s_base_and_600s_cap() {
    assert_eq!(
        FailureKind::classify("rpc eth_getLogs HTTP 429"),
        FailureKind::RateLimit
    );
    assert_eq!(
        FailureKind::classify("rpc eth_getLogs JSON-RPC error (code Some(-32097))"),
        FailureKind::RateLimit
    );
    assert_eq!(
        FailureKind::classify("rpc eth_getLogs JSON-RPC error (code Some(15))"),
        FailureKind::RateLimit
    );
    assert_eq!(
        FailureKind::classify("rpc eth_getLogs timed out"),
        FailureKind::Transient
    );

    let cfg = make_config(
        "https://rpc-a.example.com",
        500,
        &[("https://rpc-b.example.com", 500)],
    );
    let mut pool = RpcPool::new(&cfg);
    let t0 = Instant::now();
    let mut now = t0;
    for secs in [60u64, 120, 240, 480, 600, 600] {
        pool.failed_with_kind(0, FailureKind::RateLimit, "HTTP 429 rate limit", now);
        assert!(pool.ready_at(0, now).is_none());
        assert!(
            pool.ready_at(0, now + Duration::from_secs(secs - 1))
                .is_none()
        );
        now += Duration::from_secs(secs);
        assert!(pool.ready_at(0, now).is_some());
    }
}

#[test]
fn succeeded_decays_failures_gradually_and_ready_indices_prioritizes_healthy() {
    let cfg = make_config(
        "https://rpc-a.example.com",
        500,
        &[("https://rpc-b.example.com", 500)],
    );
    let mut pool = RpcPool::new(&cfg);
    let t0 = Instant::now();

    assert_eq!(pool.ready_indices_at(t0), vec![0, 1]);

    // Fail primary twice, then advance past its 30s cooldown.
    pool.failed_at(0, t0);
    pool.failed_at(0, t0 + Duration::from_secs(15));
    let after_cooldown = t0 + Duration::from_secs(45);
    assert_eq!(pool.ready_indices_at(after_cooldown), vec![1, 0]);

    // One success decays failures from 2 -> 1, so index 1 (failures=0) still leads.
    pool.succeeded(0);
    assert_eq!(pool.ready_indices_at(after_cooldown), vec![1, 0]);

    // Second success decays failures from 1 -> 0, restoring pool order.
    pool.succeeded(0);
    assert_eq!(pool.ready_indices_at(after_cooldown), vec![0, 1]);
}

#[test]
fn sanitize_reason_strips_urls_and_controls() {
    let sanitized = sanitize_reason("upstream https://secret.example.com/v2/key123\nfailed");
    assert!(!sanitized.contains("secret.example.com"));
    assert!(!sanitized.contains('\n'));
    assert!(sanitized.contains("<url>"));
}

#[test]
fn failure_kind_does_not_misclassify_block_numbers_or_code_150_as_rate_limit() {
    assert_eq!(
        FailureKind::classify("range probe for block 68904290: rpc eth_getBlockByNumber timed out"),
        FailureKind::Transient
    );
    assert_eq!(
        FailureKind::classify("rpc eth_getLogs JSON-RPC error (code Some(150))"),
        FailureKind::Transient
    );
    assert_eq!(
        FailureKind::classify("rpc eth_getLogs JSON-RPC error code 150"),
        FailureKind::Transient
    );
    assert_eq!(
        FailureKind::classify("rpc eth_getLogs JSON-RPC error (code Some(15))"),
        FailureKind::RateLimit
    );
    assert_eq!(
        FailureKind::classify("rpc eth_getLogs JSON-RPC error code 15: throttled"),
        FailureKind::RateLimit
    );
    assert_eq!(
        FailureKind::classify("upstream status 429"),
        FailureKind::RateLimit
    );
}
