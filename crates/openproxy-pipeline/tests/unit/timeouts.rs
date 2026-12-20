use super::*;

#[test]
fn test_timeout_resolution() {
    let defaults = Timeouts {
        connect: Duration::from_millis(100),
        request_send: Duration::from_millis(200),
        ttft: Duration::from_millis(300),
        idle_chunk: Duration::from_millis(400),
        total: Duration::from_millis(500),
    };

    let resolved = resolve(&defaults, None);
    assert_eq!(resolved.ttft, Duration::from_millis(300));
    assert_eq!(resolved.idle_chunk, Duration::from_millis(400));

    let overrides = ModelTimeoutOverrides {
        ttft_ms: Some(1000),
        idle_chunk_ms: None,
    };
    let resolved2 = resolve(&defaults, Some(&overrides));
    assert_eq!(resolved2.ttft, Duration::from_secs(1));
    assert_eq!(resolved2.idle_chunk, Duration::from_millis(400));
}

#[test]
fn combo_timeout_overrides_replace_only_explicit_phases() {
    let defaults = Timeouts::from_config(&openproxy_types::config::TimeoutsConfig::default());
    let model = ModelTimeoutOverrides {
        ttft_ms: Some(15_000),
        idle_chunk_ms: Some(16_000),
    };
    let inherited = apply_antigravity_floor(resolve(&defaults, Some(&model)));
    let resolved = inherited
        .with_combo_overrides(Some(&ComboTimeoutOverrides {
            connect_ms: Some(1),
            request_send_ms: Some(3000),
            ttft_ms: Some(10_000),
            total_ms: Some(25_000),
            ..Default::default()
        }))
        .as_resolved();
    assert_eq!(resolved.dns_ms, 1);
    assert_eq!(resolved.dial_ms, 1);
    assert_eq!(resolved.tls_ms, 1);
    assert_eq!(resolved.write_ms, 3000);
    assert_eq!(resolved.headers_ms, 10_000);
    assert_eq!(resolved.body_chunk_ms, ANTIGRAVITY_MIN_TIMEOUT_MS);
    assert_eq!(resolved.total_ms, 25_000);
    assert_eq!(inherited.with_combo_overrides(None).ttft, inherited.ttft);
    assert_eq!(
        resolve(&defaults, Some(&model)).ttft,
        Duration::from_secs(15)
    );
}

#[test]
fn test_model_timeout_overrides_from_json() {
    let overrides = ModelTimeoutOverrides::from_json(None).unwrap();
    assert!(overrides.is_empty());
    assert_eq!(overrides.ttft_ms, None);
    assert_eq!(overrides.idle_chunk_ms, None);

    let overrides = ModelTimeoutOverrides::from_json(Some("")).unwrap();
    assert!(overrides.is_empty());

    let overrides =
        ModelTimeoutOverrides::from_json(Some(r#"{"ttft_ms": 1000, "idle_chunk_ms": 2000}"#))
            .unwrap();
    assert!(!overrides.is_empty());
    assert_eq!(overrides.ttft_ms, Some(1000));
    assert_eq!(overrides.idle_chunk_ms, Some(2000));

    let overrides = ModelTimeoutOverrides::from_json(Some(r#"{"ttft_ms": 1000}"#)).unwrap();
    assert!(!overrides.is_empty());
    assert_eq!(overrides.ttft_ms, Some(1000));
    assert_eq!(overrides.idle_chunk_ms, None);

    let overrides = ModelTimeoutOverrides::from_json(Some(r#"{"ttft_ms": "not an int"}"#));
    assert!(overrides.is_err());
}

#[test]
fn test_apply_antigravity_floor_lifts_below_120s() {
    let low_timeouts = Timeouts {
        connect: Duration::from_millis(5_000),
        request_send: Duration::from_millis(10_000),
        ttft: Duration::from_millis(6_000),
        idle_chunk: Duration::from_millis(30_000),
        total: Duration::from_millis(60_000),
    };
    let floored = apply_antigravity_floor(low_timeouts);
    assert_eq!(floored.connect, Duration::from_millis(5_000));
    assert_eq!(floored.request_send, Duration::from_millis(10_000));
    assert_eq!(
        floored.ttft,
        Duration::from_millis(ANTIGRAVITY_MIN_TIMEOUT_MS)
    );
    assert_eq!(
        floored.idle_chunk,
        Duration::from_millis(ANTIGRAVITY_MIN_TIMEOUT_MS)
    );
    assert_eq!(
        floored.total,
        Duration::from_millis(ANTIGRAVITY_MIN_TIMEOUT_MS)
    );
}

#[test]
fn test_apply_antigravity_floor_preserves_larger_budgets() {
    let large_timeouts = Timeouts {
        connect: Duration::from_millis(5_000),
        request_send: Duration::from_millis(10_000),
        ttft: Duration::from_millis(180_000),
        idle_chunk: Duration::from_millis(240_000),
        total: Duration::from_millis(600_000),
    };
    let floored = apply_antigravity_floor(large_timeouts);
    assert_eq!(floored.ttft, Duration::from_millis(180_000));
    assert_eq!(floored.idle_chunk, Duration::from_millis(240_000));
    assert_eq!(floored.total, Duration::from_millis(600_000));
}

#[test]
fn test_apply_codex_floor_lifts_idle_and_total_without_inflating_ttft() {
    let low_timeouts = Timeouts {
        connect: Duration::from_millis(5_000),
        request_send: Duration::from_millis(10_000),
        ttft: Duration::from_millis(6_000),
        idle_chunk: Duration::from_millis(30_000),
        total: Duration::from_millis(60_000),
    };
    let floored = apply_codex_floor(low_timeouts);
    assert_eq!(floored.connect, Duration::from_millis(5_000));
    assert_eq!(floored.request_send, Duration::from_millis(10_000));
    assert_eq!(floored.ttft, Duration::from_millis(6_000));
    assert_eq!(
        floored.idle_chunk,
        Duration::from_millis(CODEX_MIN_IDLE_CHUNK_MS)
    );
    assert_eq!(
        floored.total,
        Duration::from_millis(CODEX_MIN_IDLE_CHUNK_MS)
    );
}

#[test]
fn test_apply_codex_floor_preserves_larger_budgets() {
    let large_timeouts = Timeouts {
        connect: Duration::from_millis(5_000),
        request_send: Duration::from_millis(10_000),
        ttft: Duration::from_millis(60_000),
        idle_chunk: Duration::from_millis(300_000),
        total: Duration::from_millis(600_000),
    };
    let floored = apply_codex_floor(large_timeouts);
    assert_eq!(floored.ttft, Duration::from_millis(60_000));
    assert_eq!(floored.idle_chunk, Duration::from_millis(300_000));
    assert_eq!(floored.total, Duration::from_millis(600_000));
}
