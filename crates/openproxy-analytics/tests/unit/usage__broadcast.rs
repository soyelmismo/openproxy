use super::*;

#[test]
fn test_with_attempt_key() {
    with_attempt_key("tr-123", "req-456", |k| assert_eq!(k, "tr-123"));
    with_attempt_key("", "req-456", |k| assert_eq!(k, "req-456:unknown"));
    let long_id = "a".repeat(120);
    with_attempt_key("", &long_id, |k| {
        assert_eq!(k, format!("{long_id}:unknown"))
    });
}

fn dummy_attempt(key: &str, updated_at_ms: u64) -> openproxy_types::usage::InflightAttempt {
    openproxy_types::usage::InflightAttempt {
        attempt_key: key.to_string(),
        request_id: key.to_string(),
        trace_id: key.to_string(),
        provider_id: "p".to_string(),
        upstream_model_id: "m".to_string(),
        started_at_ms: updated_at_ms,
        updated_at_ms,
        stage: "started".to_string(),
        stage_seq: 0,
        stage_rank: 0,
        elapsed_ms_at_event: 0,
        connect_ms: None,
        ttft_ms: None,
        status_code: None,
        terminal: false,
        terminal_kind: None,
        error: None,
        row_id: None,
        source: "live".into(),
        endpoint_kind: None,
        api_key_id: None,
        session_hash: None,
    }
}

#[test]
fn insert_inflight_bounded_evicts_expired_and_enforces_cap() {
    let reg = dashmap::DashMap::new();
    let now_ms = 1_000_000u64;

    // Fill to cap=2 with one expired entry and one fresh entry.
    assert!(insert_inflight_bounded(
        &reg,
        "stale".into(),
        dummy_attempt("stale", now_ms - INFLIGHT_TTL_MS - 1),
        now_ms,
        2
    ));
    assert!(insert_inflight_bounded(
        &reg,
        "fresh1".into(),
        dummy_attempt("fresh1", now_ms),
        now_ms,
        2
    ));
    assert_eq!(reg.len(), 2);

    // Next insert must prune the expired entry and succeed.
    assert!(insert_inflight_bounded(
        &reg,
        "fresh2".into(),
        dummy_attempt("fresh2", now_ms),
        now_ms,
        2
    ));
    assert!(!reg.contains_key("stale"));
    assert_eq!(reg.len(), 2);

    // Now all entries are fresh and at cap=2: next insert must be dropped.
    assert!(!insert_inflight_bounded(
        &reg,
        "overflow".into(),
        dummy_attempt("overflow", now_ms),
        now_ms,
        2
    ));
    assert_eq!(reg.len(), 2);
    assert!(!reg.contains_key("overflow"));
}
