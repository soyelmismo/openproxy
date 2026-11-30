use super::*;

#[test]
fn test_stage_event_minimal() {
    let ev = stage_event!(
        request_id: "req-1",
        trace_id: "trace-1",
        stage: "started",
        elapsed_ms: 10,
    );
    assert_eq!(ev.request_id, "req-1");
    assert_eq!(ev.trace_id, "trace-1");
    assert_eq!(ev.stage, "started");
    assert_eq!(ev.elapsed_ms, 10);
    assert!(ev.provider_id.is_none());
    assert!(ev.connect_ms.is_none());
    assert!(ev.ttft_ms.is_none());
    assert!(ev.status_code.is_none());
    assert!(ev.error.is_none());
}

#[test]
fn test_stage_event_full_fields() {
    let provider = crate::ids::ProviderId::new("openai");
    let model = crate::ids::ModelId::new("gpt-4o");
    let ev = stage_event!(
        request_id: "req-2",
        trace_id: "trace-2",
        stage: "completed",
        elapsed_ms: 250,
        provider_id: &provider,
        upstream_model_id: &model,
        connect_ms: 45,
        ttft_ms: 120,
        status_code: 200,
        error: None::<String>,
        stop_reason: "stop",
        timestamp: "2026-08-18T00:00:00Z",
        endpoint_kind: EndpointKind::Chat,
    );
    assert_eq!(ev.request_id, "req-2");
    assert_eq!(ev.provider_id.as_deref(), Some("openai"));
    assert_eq!(ev.upstream_model_id.as_deref(), Some("gpt-4o"));
    assert_eq!(ev.connect_ms, Some(45));
    assert_eq!(ev.ttft_ms, Some(120));
    assert_eq!(ev.status_code, Some(200));
    assert_eq!(ev.stop_reason.as_deref(), Some("stop"));
    assert_eq!(ev.endpoint_kind, Some(EndpointKind::Chat));
}

#[test]
fn test_usage_input_flags() {
    let mut input = UsageInput {
        request_id: RequestId::new(),
        trace_id: "trace-1".to_string(),
        attempt: 1,
        provider_id: ProviderId::new("openai"),
        account_id: None,
        combo_id: None,
        combo_target_id: None,
        model_row_id: None,
        upstream_model_id: "gpt-4o".to_string(),
        prompt_tokens: None,
        completion_tokens: None,
        cached_tokens: None,
        connect_ms: None,
        ttft_ms: None,
        total_ms: 100,
        status_code: 200,
        error_msg: None,
        race_total: 1,
        api_key_id: None,
        request_body_json: None,
        response_body_json: None,
        request_headers: None,
        response_headers: None,
        error_message: None,
        race_attempts: 1,
        stop_reason: None,
        compression_savings_pct: None,
        compression_techniques: None,
        pii_redacted: None,
        endpoint_kind: EndpointKind::Chat,
        proxy_url: None,
        proxy_status: None,
        flags: 0,
        audio_ms: None,
        session_hash: None,
        max_chunk_gap_ms: None,
        avg_chunk_gap_ms: None,
    };

    assert!(!input.has_flag(USAGE_FLAG_IS_STREAMING));
    assert!(!input.has_flag(USAGE_FLAG_CLIENT_RESPONSE));
    input.set_flag(USAGE_FLAG_IS_STREAMING);
    input.set_flag(USAGE_FLAG_CLIENT_RESPONSE);
    assert!(input.has_flag(USAGE_FLAG_IS_STREAMING));
    assert!(input.has_flag(USAGE_FLAG_CLIENT_RESPONSE));
    assert!(!input.has_flag(USAGE_FLAG_RACE_LOST));
}

#[test]
fn test_recent_usage_row_flags_and_serde() {
    let row = RecentUsageRow {
        request_id: "req-1".to_string(),
        trace_id: "trace-1".to_string(),
        provider_id: ProviderId::new("openai"),
        upstream_model_id: "gpt-4o".to_string(),
        created_at: "2026-08-28T00:00:00Z".to_string(),
        error_message: None,
        stop_reason: None,
        compression_techniques: None,
        pii_redacted: None,
        proxy_url: None,
        proxy_status: None,
        request_body_json: None,
        response_body_json: None,
        request_headers: None,
        response_headers: None,
        id: crate::ids::UsageId(42),
        total_ms: 250,
        cost_usd: Some(0.005),
        connect_ms: None,
        ttft_ms: None,
        compression_savings_pct: None,
        prompt_tokens: Some(100),
        completion_tokens: Some(50),
        cached_tokens: None,
        status_code: 200,
        race_total: Some(2),
        race_attempts: Some(2),
        flags: USAGE_FLAG_IS_STREAMING | USAGE_FLAG_CLIENT_RESPONSE | USAGE_FLAG_STREAM_COMPLETE,
        endpoint_kind: EndpointKind::Chat,
        api_key_id: Some(999),
        audio_ms: None,
        // Max u64: proves the wire keeps full 64-bit precision as a string.
        session_hash: Some(u64::MAX),
        charged_units: Some(5_000),
        credits_debited: true,
    };

    assert!(row.has_flag(USAGE_FLAG_IS_STREAMING));
    assert!(row.has_flag(USAGE_FLAG_CLIENT_RESPONSE));
    assert!(row.has_flag(USAGE_FLAG_STREAM_COMPLETE));
    assert!(!row.has_flag(USAGE_FLAG_RACE_LOST));

    let json = serde_json::to_string(&row).expect("serialize");
    assert!(json.contains("\"is_streaming\":true"));
    assert!(json.contains("\"client_response\":true"));
    assert!(json.contains("\"stream_complete\":true"));
    assert!(json.contains("\"race_lost\":false"));
    // Session hash rides as a decimal STRING, never a lossy JS number.
    assert!(json.contains("\"session_hash\":\"18446744073709551615\""));

    let deserialized: RecentUsageRow = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(deserialized.flags, row.flags);
    assert_eq!(deserialized.id, crate::ids::UsageId(42));
    assert_eq!(deserialized.session_hash, Some(u64::MAX));
    // The charged amount and the marker survive the wire, and the derived
    // verdict rides along so the UI never has to re-derive it.
    assert!(json.contains("\"charged_units\":5000"));
    assert!(json.contains("\"credits_debited\":true"));
    assert!(json.contains("\"charge_state\":\"charged\""));
    assert_eq!(deserialized.charged_units, Some(5_000));
    assert!(deserialized.credits_debited);
    assert_eq!(deserialized.charge_state(), ChargeState::Charged);
}

#[test]
fn test_redact_for_broadcast_redacts_proxy_url_credentials() {
    let make_row = |proxy_url: &str| RecentUsageRow {
        request_id: "req-1".to_string(),
        trace_id: "trace-1".to_string(),
        provider_id: ProviderId::new("openai"),
        upstream_model_id: "gpt-4o".to_string(),
        created_at: "2026-08-28T00:00:00Z".to_string(),
        error_message: None,
        stop_reason: None,
        compression_techniques: None,
        pii_redacted: None,
        proxy_url: Some(proxy_url.to_string()),
        proxy_status: None,
        request_body_json: Some(serde_json::json!({"secret": "body"})),
        response_body_json: Some(serde_json::json!({"secret": "resp"})),
        request_headers: Some(std::collections::BTreeMap::from([(
            "authorization".to_string(),
            "Bearer secret".to_string(),
        )])),
        response_headers: Some(std::collections::BTreeMap::new()),
        id: crate::ids::UsageId(1),
        total_ms: 100,
        cost_usd: None,
        connect_ms: None,
        ttft_ms: None,
        compression_savings_pct: None,
        prompt_tokens: None,
        completion_tokens: None,
        cached_tokens: None,
        status_code: 200,
        race_total: None,
        race_attempts: None,
        flags: 0,
        endpoint_kind: EndpointKind::Chat,
        api_key_id: None,
        audio_ms: None,
        session_hash: None,
        charged_units: None,
        credits_debited: false,
    };

    let r1 = redact_for_broadcast(make_row("http://user:pass@proxy:8080"));
    assert_eq!(
        r1.proxy_url.as_deref(),
        Some("http://[REDACTED]@proxy:8080")
    );
    assert!(r1.request_body_json.is_none());
    assert!(r1.response_body_json.is_none());
    assert!(r1.request_headers.is_none());
    assert!(r1.response_headers.is_none());

    let r2 = redact_for_broadcast(make_row("socks4://user@proxy:1080"));
    assert_eq!(
        r2.proxy_url.as_deref(),
        Some("socks4://[REDACTED]@proxy:1080")
    );
}
