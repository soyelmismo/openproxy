use super::*;

#[test]
fn test_session_affinity_lifecycle() {
    let registry = SessionAffinityRegistry::new();
    let key = SessionAffinityKey {
        api_key_id: Some(ApiKeyId(1)),
        session_hash: 12345,
        combo_id: ComboId(505),
    };
    let target = ComboTargetId(5368);

    assert_eq!(registry.get(key), None);

    registry.set(key, target);
    assert_eq!(registry.get(key), Some(target));

    registry.invalidate(&key);
    assert_eq!(registry.get(key), None);
}

#[test]
fn test_session_affinity_isolates_tenants() {
    let registry = SessionAffinityRegistry::new();
    let tenant_a = SessionAffinityKey {
        api_key_id: Some(ApiKeyId(10)),
        session_hash: 42,
        combo_id: ComboId(505),
    };
    let tenant_b = SessionAffinityKey {
        api_key_id: Some(ApiKeyId(20)),
        session_hash: 42,
        combo_id: ComboId(505),
    };

    registry.set(tenant_a, ComboTargetId(100));
    registry.set(tenant_b, ComboTargetId(200));

    assert_eq!(registry.get(tenant_a), Some(ComboTargetId(100)));
    assert_eq!(registry.get(tenant_b), Some(ComboTargetId(200)));

    registry.invalidate(&tenant_a);
    assert_eq!(registry.get(tenant_a), None);
    assert_eq!(registry.get(tenant_b), Some(ComboTargetId(200)));
}

#[test]
fn test_session_affinity_enforces_capacity_bound() {
    let registry = SessionAffinityRegistry::with_capacity_limit(8);
    for i in 0..32u64 {
        let key = SessionAffinityKey {
            api_key_id: Some(ApiKeyId(1)),
            session_hash: i,
            combo_id: ComboId(505),
        };
        registry.set(key, ComboTargetId(i as i64));
        assert!(
            registry.len() <= 8,
            "registry exceeded capacity bound: {}",
            registry.len()
        );
    }
    let newest = SessionAffinityKey {
        api_key_id: Some(ApiKeyId(1)),
        session_hash: 31,
        combo_id: ComboId(505),
    };
    assert_eq!(registry.get(newest), Some(ComboTargetId(31)));
}

#[test]
fn test_extract_session_hash_returns_none_for_zdr() {
    let (_tx, rx) = tokio::sync::watch::channel(None);
    let mut headers = std::collections::BTreeMap::new();
    headers.insert("x-session-id".to_string(), "session-abc-123".to_string());
    let mut req = crate::PipelineRequest {
        request_id: openproxy_types::ids::RequestId::new(),
        trace_id: openproxy_types::ids::TraceId::new(),
        combo_id: ComboId(1),
        openai_request: std::sync::Arc::new(openproxy_types::OpenAIRequest {
            model: "gpt-4o".into(),
            messages: vec![openproxy_types::OpenAIMessage {
                role: "user".into(),
                content: Some(serde_json::Value::String("hello world".into())),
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
            user: Some("user-42".into()),
            extra: serde_json::Map::new(),
        }),
        client_disconnected: rx,
        stream_sink: None,
        api_key_id: Some(ApiKeyId(1)),
        race_cancel: None,
        combo_override: None,
        targets_override: None,
        request_headers: std::sync::Arc::new(headers),
        request_body_json: None,
        race_cancelled: false,
        endpoint_kind: openproxy_types::endpoint::EndpointKind::Chat,
        compressed_messages: std::sync::Arc::new(std::sync::OnceLock::new()),
        pii_session: std::sync::Arc::new(parking_lot::Mutex::new(None)),
        compression_stats: std::sync::Arc::new(parking_lot::Mutex::new(None)),
        proxy_override: None,
        active_system_prefix: None,
        pinned_adapters: Default::default(),
        zdr: false,
    };

    assert!(SessionAffinityRegistry::extract_session_hash(&req).is_some());
    req.zdr = true;
    assert_eq!(SessionAffinityRegistry::extract_session_hash(&req), None);
}
