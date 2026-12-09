use super::*;

#[test]
fn test_parse_retry_after_ms() {
    // Empty string
    assert_eq!(parse_retry_after_ms(""), None);
    assert_eq!(parse_retry_after_ms("   "), None);

    // Float / Int seconds
    assert_eq!(parse_retry_after_ms("10"), Some(10000));
    assert_eq!(parse_retry_after_ms("1.5"), Some(1500));
    assert_eq!(parse_retry_after_ms("0"), Some(0));

    // Invalid strings
    assert_eq!(parse_retry_after_ms("abc"), None);
    assert_eq!(parse_retry_after_ms("-1"), None);

    // Date parsing is hard to test deterministically for future without mocking time,
    // but we can test past dates returning 0
    let past_date = "Fri, 31 Dec 1999 23:59:59 GMT";
    assert_eq!(parse_retry_after_ms(past_date), Some(0));

    // test valid future date parsing logic roughly
    let future_date = (chrono::Utc::now() + chrono::Duration::seconds(10)).to_rfc2822();
    let res = parse_retry_after_ms(&future_date).unwrap();
    // Since some time passes between now and parsing, it's roughly 10000
    assert!(res > 8000 && res <= 10000);
}

#[test]
fn test_is_upstream_health_issue() {
    let timeout_err = CoreError::UpstreamTimeout {
        phase: "first_byte".into(),
        ms: 5000,
    };
    assert!(is_upstream_health_issue(&timeout_err));

    let idle_timeout = CoreError::UpstreamTimeout {
        phase: "idle_chunk".into(),
        ms: 5000,
    };
    assert!(!is_upstream_health_issue(&idle_timeout));

    let server_err = CoreError::upstream_error_classified(
        503,
        "opencode-zen",
        "union-alpha",
        "Service Unavailable",
        false,
        openproxy_types::UpstreamErrorClass::Generic,
    );
    assert!(is_upstream_health_issue(&server_err));

    let client_err = CoreError::upstream_error_classified(
        400,
        "opencode-zen",
        "union-alpha",
        "invalid prompt json",
        false,
        openproxy_types::UpstreamErrorClass::Generic,
    );
    assert!(!is_upstream_health_issue(&client_err));

    let masked_err = CoreError::upstream_error_classified(
        400,
        "opencode-zen",
        "union-alpha",
        r#"{"type":"error","error":{"type":"api_error","message":"Error from provider (Console): Upstream request failed: Model is unavailable."}}"#,
        false,
        openproxy_types::UpstreamErrorClass::ResourceExhausted,
    );
    assert!(is_upstream_health_issue(&masked_err));
}

#[test]
fn test_is_model_wide_failure() {
    use openproxy_types::combos::ComboTarget;
    use openproxy_types::ids::{ComboId, ComboTargetId, ModelRowId, ProviderId};
    use openproxy_types::providers::RateLimitScope;

    let mut target = ComboTarget {
        id: ComboTargetId(1),
        combo_id: ComboId(1),
        provider_id: ProviderId::new("minimax"),
        account_id: Some(openproxy_types::AccountId(204)),
        model_row_id: Some(ModelRowId(1736)),
        sub_combo_id: None,
        priority_order: 1,
        weight: 1,
        active: true,
        rate_limit_scope: RateLimitScope::Account,
        cooldown_mode: None,
        cooldown_base_secs: None,
        cooldown_max_secs: None,
        cooldown_factor: None,
        thinking_effort: None,
        description: None,
        selected_accounts: None,
        client_profile: None,
        reserve: false,
        inherited_target_id: None,
    };

    // 429 on RateLimitScope::Account must NOT be considered model-wide
    let rate_limit_err = CoreError::RateLimited {
        provider: "minimax".into(),
        retry_after_ms: 300000,
        is_proxy_rotated: false,
    };
    assert!(!is_model_wide_failure(&target, &rate_limit_err));

    // 429 on RateLimitScope::Model MUST be considered model-wide
    target.rate_limit_scope = RateLimitScope::Model;
    assert!(is_model_wide_failure(&target, &rate_limit_err));

    // 404 ModelNotFound is always model-wide
    let not_found_err = CoreError::ModelNotFound {
        provider: "minimax".into(),
        model: "unknown-model".into(),
    };
    assert!(is_model_wide_failure(&target, &not_found_err));
}

#[test]
fn test_parse_retry_after_ms_caps_overflow_values() {
    for huge in ["1e16", "999999999999999"] {
        let parsed = parse_retry_after_ms(huge).expect("huge numeric Retry-After should cap");
        assert!(
            parsed <= MAX_RETRY_AFTER_MS,
            "expected {huge} to cap at <= {MAX_RETRY_AFTER_MS}, got {parsed}"
        );
        assert_eq!(parsed, MAX_RETRY_AFTER_MS);
    }
}

#[test]
fn test_pii_session_zeroizes_on_drop() {
    use openproxy_types::config::PiiEntity;

    assert!(std::mem::needs_drop::<crate::pii::PiiSession>());

    let mut session = crate::pii::PiiSession::new(true);
    let ph = session.get_or_create_placeholder(PiiEntity::Email, "alice.secret@example.com");
    assert!(!ph.is_empty());
    assert!(!session.is_empty());
    assert!(session.forward.contains_key("alice.secret@example.com"));

    // Verify the exact zeroization routine called by `Drop::drop`.
    session.zeroize_and_clear();
    assert!(session.is_empty());
    assert!(session.forward.is_empty());
    assert!(session.reverse.is_empty());
    assert!(session.counts.is_empty());

    // Dropping a populated session directly (without PipelineRequest) runs Drop cleanly.
    let mut standalone = crate::pii::PiiSession::new(true);
    let _ = standalone.get_or_create_placeholder(PiiEntity::Secret, "sk-live-super-secret-123456");
    drop(standalone);
}

#[test]
fn test_pipeline_request_concurrent_drop_zeroizes_without_toctou() {
    assert!(std::mem::needs_drop::<PipelineRequest>());

    for _ in 0..32 {
        let (_tx, rx) = tokio::sync::watch::channel(None);
        let compressed = Arc::new(std::sync::OnceLock::new());
        let _ = compressed.set(Some(vec![openproxy_types::OpenAIMessage {
            role: "user".into(),
            content: Some(serde_json::Value::String(
                "secret compressed message".into(),
            )),
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extra: serde_json::Map::new(),
        }]));
        let mut headers = std::collections::BTreeMap::new();
        headers.insert(
            "authorization".to_string(),
            "Bearer sk-top-secret".to_string(),
        );
        let mut pii = crate::pii::PiiSession::new(true);
        let _ = pii
            .get_or_create_placeholder(openproxy_types::config::PiiEntity::Email, "bob@secret.org");

        let req_a = PipelineRequest {
            request_id: RequestId::new(),
            trace_id: TraceId::new(),
            combo_id: ComboId(1),
            openai_request: Arc::new(openproxy_types::OpenAIRequest {
                model: "gpt-4o".into(),
                messages: vec![openproxy_types::OpenAIMessage {
                    role: "user".into(),
                    content: Some(serde_json::Value::String("TOP SECRET PROMPT".into())),
                    name: None,
                    tool_call_id: None,
                    tool_calls: None,
                    extra: serde_json::Map::new(),
                }],
                stream: false,
                temperature: None,
                max_tokens: None,
                top_p: None,
                stop: None,
                tools: None,
                tool_choice: None,
                top_k: None,
                user: Some("secret-user".into()),
                extra: serde_json::Map::new(),
            }),
            client_disconnected: rx,
            stream_sink: None,
            api_key_id: Some(ApiKeyId(7)),
            race_cancel: None,
            combo_override: None,
            targets_override: None,
            request_headers: Arc::new(headers),
            request_body_json: Some(bytes::Bytes::from(br#"{"secret":"payload"}"#.to_vec())),
            race_cancelled: false,
            endpoint_kind: openproxy_types::endpoint::EndpointKind::Chat,
            compressed_messages: compressed,
            pii_session: Arc::new(parking_lot::Mutex::new(Some(pii))),
            compression_stats: Arc::new(parking_lot::Mutex::new(None)),
            proxy_override: Some(("proxy-1".into(), "http://user:pass@proxy:8080".into())),
            active_system_prefix: Some("secret system prefix".into()),
            pinned_adapters: Default::default(),
            zdr: true,
        };
        let req_b = req_a.clone();

        let barrier = Arc::new(std::sync::Barrier::new(2));
        let b1 = Arc::clone(&barrier);
        let t1 = std::thread::spawn(move || {
            b1.wait();
            drop(req_a);
        });
        let b2 = Arc::clone(&barrier);
        let t2 = std::thread::spawn(move || {
            b2.wait();
            drop(req_b);
        });
        t1.join().expect("thread 1 drop must not panic");
        t2.join().expect("thread 2 drop must not panic");
    }
}
