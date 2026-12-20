use super::*;
use openproxy_pipeline::circuit_breaker::CircuitBreakerRegistry;
use openproxy_types::config::CircuitBreakerConfig;

fn open_test_pool() -> (DbPool, std::path::PathBuf) {
    let pool = DbPool::test_pool_with_prefix("openproxy-unary-test").expect("open pool");
    let path = pool.path().to_path_buf();
    (pool, path)
}

#[test]
fn test_resolve_unary_targets_not_found() {
    let (pool, _path) = open_test_pool();
    let plan = RoutingPlan::NotFound {
        model: "nonexistent".to_string(),
        hint: Some("check model name".to_string()),
    };
    let err = resolve_unary_targets(
        &pool,
        plan,
        "nonexistent",
        EndpointKind::Image,
        None,
        Instant::now(),
    )
    .unwrap_err();
    assert!(matches!(err, CoreError::ModelNotFound { .. }));
}

#[test]
fn test_unary_combo_respects_selected_accounts_without_fallback() {
    let (pool, _path) = open_test_pool();
    {
        let conn = pool.writer();
        conn.execute_batch(
            "INSERT INTO providers (id, name, base_url, auth_type, format) VALUES
                ('p_select', 'Selection', 'https://example.com', 'bearer', 'openai');
             INSERT INTO models (id, provider_id, model_id, target_format, active) VALUES
                (500, 'p_select', 'embedding-x', 'openai', 1);
             INSERT INTO accounts (id, provider_id, label, health_status, priority, api_key_encrypted) VALUES
                (10, 'p_select', 'excluded', 'healthy', 1, X'010203'),
                (20, 'p_select', 'allowed', 'healthy', 2, X'010203');
             INSERT INTO combos (id, name, strategy) VALUES (100, 'restricted', 'priority');
             INSERT INTO combo_targets (id, combo_id, provider_id, model_row_id, priority_order, selected_accounts) VALUES
                (1000, 100, 'p_select', 500, 1, '[20]');",
        )
        .unwrap();
    }

    let resolve = || {
        let plan = routing::resolve(&pool.reader(), "combo:restricted").unwrap();
        resolve_unary_targets(
            &pool,
            plan,
            "combo:restricted",
            EndpointKind::Embedding,
            None,
            Instant::now(),
        )
    };
    let resolved = resolve().unwrap();
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].account_id, Some(AccountId(20)));

    openproxy_db::combos::update_target_selected_accounts(
        &pool.writer(),
        ComboTargetId(1000),
        Some("[]"),
    )
    .unwrap();
    assert!(matches!(resolve(), Err(CoreError::Validation(_))));
}

#[test]
fn test_is_target_available_healthy() {
    let (pool, _path) = open_test_pool();
    let cb = CircuitBreakerRegistry::new(&CircuitBreakerConfig::default());
    assert!(is_target_available(&pool, &cb, None, None));
}

#[test]
fn test_unary_usage_args_builder_and_from_target() {
    let (pool, _path) = open_test_pool();
    let provider = ProviderId::new("openai");
    let target = UnaryTarget {
        provider: provider.clone(),
        account_id: None,
        model_row_id: None,
        combo_target_id: None,
        upstream_model: "text-embedding-3-small".to_string(),
        combo_id: None,
    };

    let args = UnaryUsageArgs::from_target(&target, EndpointKind::Embedding, 200, 50)
        .with_tokens(Some(10), None);
    assert_eq!(args.provider_id, &provider);
    assert_eq!(args.upstream_model_id, "text-embedding-3-small");
    assert_eq!(args.endpoint_kind, EndpointKind::Embedding);
    assert_eq!(args.status_code, 200);
    assert_eq!(args.total_ms, 50);
    assert_eq!(args.prompt_tokens, Some(10));
    assert_eq!(args.completion_tokens, None);

    let built = UnaryUsageArgs::builder(&provider, "gpt-4o", EndpointKind::Chat)
        .status_code(200)
        .total_ms(120)
        .build();
    assert_eq!(built.provider_id, &provider);
    assert_eq!(built.upstream_model_id, "gpt-4o");
    assert_eq!(built.status_code, 200);
    assert_eq!(built.total_ms, 120);

    record_unary_usage(&pool, &args);
}

#[test]
fn test_map_upstream_status_error() {
    let err_429 = map_upstream_status_error(429, "openai", "gpt-4o", "rate limited");
    assert!(matches!(err_429, CoreError::RateLimited { .. }));

    let err_401 = map_upstream_status_error(401, "openai", "gpt-4o", "unauthorized");
    assert!(matches!(err_401, CoreError::Auth(_)));

    let err_403 = map_upstream_status_error(403, "openai", "gpt-4o", "forbidden");
    assert!(matches!(err_403, CoreError::Auth(_)));

    let err_400 = map_upstream_status_error(400, "openai", "gpt-4o", "bad request");
    assert!(matches!(err_400, CoreError::Validation(_)));

    let err_500 = map_upstream_status_error(500, "openai", "gpt-4o", "server error");
    assert!(matches!(
        err_500,
        CoreError::UpstreamError { status: 500, .. }
    ));

    let err_empty = map_upstream_status_error(502, "openai", "gpt-4o", "");
    match err_empty {
        CoreError::UpstreamError { status, body, .. } => {
            assert_eq!(status, 502);
            assert_eq!(body, "upstream status 502");
        }
        _ => panic!("expected UpstreamError"),
    }
}

#[test]
fn test_is_target_allowed_for_whitelisted_combo_and_strict_model() {
    let mut key = crate::api_keys::ApiKey {
        id: ApiKeyId(1),
        key_hash: "h".into(),
        key_prefix: Some("op_live_test".into()),
        label: Some("k".into()),
        scopes: vec!["chat".into()],
        allowed_models: Some(vec!["laya/laya".into()]),
        allowed_combos: Some(vec![571]),
        blacklisted_providers: None,
        allowed_providers: None,
        blacklisted_models: None,
        only_whitelisted: true,
        zdr: false,

        payg_overflow_enabled: false,
        is_active: true,
        revoked_at: None,
        expires_at: None,
        last_used_at: None,
        created_at: "2026-01-01".into(),
        created_by: Some("admin".into()),
    };

    // Allowed combo permits member targets even when allowed_providers is None
    assert!(is_target_allowed(
        Some(&key),
        ComboId(571),
        "laya",
        "laya-typed-decisions"
    ));
    // Direct synthetic combo with only_whitelisted=true and allowed_providers=None
    // permits explicitly whitelisted model when provider is not blacklisted
    assert!(is_target_allowed(
        Some(&key),
        ComboId(crate::routing::SYNTHETIC_COMBO_ID),
        "laya",
        "laya"
    ));
    // Unlisted model on synthetic combo stays denied
    assert!(!is_target_allowed(
        Some(&key),
        ComboId(crate::routing::SYNTHETIC_COMBO_ID),
        "laya",
        "other"
    ));
    // Blacklisted provider blocks direct synthetic combo even if model is listed
    key.blacklisted_providers = Some(vec!["laya".into()]);
    assert!(!is_target_allowed(
        Some(&key),
        ComboId(crate::routing::SYNTHETIC_COMBO_ID),
        "laya",
        "laya"
    ));
}

#[test]
fn zdr_guard_and_on_drop_wipe_only_when_enabled() {
    use std::sync::{Arc, Mutex};

    let ran_enabled = Arc::new(Mutex::new(false));
    let ran_disabled = Arc::new(Mutex::new(false));
    {
        let flag = Arc::clone(&ran_enabled);
        let _g = crate::unary::ZeroizeGuard::new("secret".to_string(), true, move |s| {
            openproxy_types::zdr::zeroize_string(s);
            *flag.lock().unwrap() = s.is_empty();
        });
    }
    {
        let flag = Arc::clone(&ran_disabled);
        let _g = crate::unary::ZeroizeGuard::new("keep".to_string(), false, move |_s| {
            *flag.lock().unwrap() = true;
        });
    }
    assert!(*ran_enabled.lock().unwrap());
    assert!(!*ran_disabled.lock().unwrap());

    let taken = crate::unary::ZeroizeOnDrop::new("ok".to_string(), true, |s| {
        openproxy_types::zdr::zeroize_string(s);
    })
    .take()
    .expect("take disarms guard");
    assert_eq!(taken, "ok");
}

#[test]
fn zdr_zeroize_parsed_image_multipart_body_wipes_fields_and_files() {
    let mut body = crate::images::ParsedImageMultipartBody {
        model_name: "gpt-image-1".to_string(),
        files: vec![crate::images::MultipartFile {
            name: "image".to_string(),
            file_name: "private_face.png".to_string(),
            content_type: "image/png".to_string(),
            bytes: bytes::Bytes::from(b"raw-png-bytes".to_vec()),
        }],
        form_fields: vec![("prompt".to_string(), "secret edit prompt".to_string())],
    };
    crate::images::multipart::zeroize_parsed_image_multipart_body(&mut body);
    assert!(body.form_fields.is_empty());
    assert!(body.files[0].file_name.is_empty());
    assert!(body.files[0].bytes.is_empty());
}

#[test]
fn zdr_zeroize_system_one_request_and_response_wipes_fields() {
    use openproxy_types::systemone::{
        SystemOneAnswer, SystemOneQuestion, SystemOneQuestionType, SystemOneRequest,
        SystemOneResponse,
    };
    use std::collections::BTreeMap;

    let mut questions = BTreeMap::new();
    questions.insert(
        "secret_q".to_string(),
        SystemOneQuestion {
            question_type: SystemOneQuestionType::Choice,
            instructions: "Classify confidential ticket".to_string(),
            criteria: Some(serde_json::json!({"a": "secret criterion"})),
            options: Some(vec!["opt_a".to_string(), "opt_b".to_string()]),
        },
    );
    let mut req = SystemOneRequest {
        state: serde_json::json!({"ticket": "private user payload"}),
        model: Some("jev-latest".to_string()),
        questions,
    };
    crate::systemone::zeroize_system_one_request(&mut req);
    assert_eq!(req.state, serde_json::json!({}));
    assert!(req.model.as_deref().is_none_or(str::is_empty));
    assert!(req.questions.is_empty());

    let mut answers = BTreeMap::new();
    let mut legend = BTreeMap::new();
    legend.insert("k".to_string(), "secret_legend".to_string());
    let mut probs = BTreeMap::new();
    probs.insert("opt_a".to_string(), 0.99);
    answers.insert(
        "secret_q".to_string(),
        SystemOneAnswer {
            question_type: SystemOneQuestionType::Choice,
            choice: Some("opt_a".to_string()),
            score: None,
            noul: None,
            confidence: Some(0.99),
            probabilities: Some(probs),
            legend: Some(legend),
            response: Some("private rationale".to_string()),
        },
    );
    let mut resp = SystemOneResponse {
        model: Some("jev-latest".to_string()),
        answers,
        usage: None,
    };
    crate::systemone::zeroize_system_one_response(&mut resp);
    assert!(resp.model.as_deref().is_none_or(str::is_empty));
    assert!(resp.answers.is_empty());
}

#[test]
fn zdr_zeroize_f32_slice_and_on_drop_as_mut() {
    let mut vec = vec![1.25_f32, -3.5_f32, 42.0_f32];
    crate::unary::zeroize_f32_slice(&mut vec);
    assert_eq!(vec, vec![0.0_f32, 0.0_f32, 0.0_f32]);

    let mut guard = crate::unary::ZeroizeOnDrop::new(vec!["a".to_string()], true, |items| {
        for s in items.iter_mut() {
            openproxy_types::zdr::zeroize_string(s);
        }
        items.clear();
    });
    if let Some(v) = guard.as_mut() {
        v.push("b".to_string());
    }
    let taken = guard.take().expect("take disarms guard");
    assert_eq!(taken, vec!["a".to_string(), "b".to_string()]);
}

#[test]
fn test_unary_combo_rejects_missing_api_key_fail_closed() {
    let (pool, _path) = open_test_pool();
    {
        let conn = pool.writer();
        conn.execute_batch(
            "INSERT INTO providers (id, name, base_url, auth_type, format) VALUES
                ('p_s2', 'S2 Prov', 'https://example.com', 'bearer', 'openai');
             INSERT INTO models (id, provider_id, model_id, target_format, active) VALUES
                (501, 'p_s2', 'embed-s2', 'openai', 1);
             INSERT INTO accounts (id, provider_id, label, health_status, priority, api_key_encrypted) VALUES
                (11, 'p_s2', 'acc', 'healthy', 1, X'010203');
             INSERT INTO combos (id, name, strategy) VALUES (101, 's2-combo', 'priority');
             INSERT INTO combo_targets (id, combo_id, provider_id, account_id, model_row_id, priority_order) VALUES
                (1001, 101, 'p_s2', 11, 501, 1);",
        )
        .unwrap();
    }

    let plan = routing::resolve(&pool.reader(), "combo:s2-combo").unwrap();
    let err = resolve_unary_targets(
        &pool,
        plan,
        "combo:s2-combo",
        EndpointKind::Embedding,
        Some(ApiKeyId(999_999)),
        Instant::now(),
    )
    .unwrap_err();
    assert!(
        matches!(err, CoreError::Auth(_)),
        "missing api_key_id must fail closed with CoreError::Auth, got {err:?}"
    );
}

#[test]
fn test_unary_combo_skips_cross_provider_account() {
    let (pool, _path) = open_test_pool();
    {
        let conn = pool.writer();
        conn.execute_batch(
            "INSERT INTO providers (id, name, base_url, auth_type, format) VALUES
                ('p_a', 'Prov A', 'https://a.example', 'bearer', 'openai'),
                ('p_b', 'Prov B', 'https://b.example', 'bearer', 'openai');
             INSERT INTO models (id, provider_id, model_id, target_format, active) VALUES
                (502, 'p_a', 'embed-a', 'openai', 1);
             INSERT INTO accounts (id, provider_id, label, health_status, priority, api_key_encrypted) VALUES
                (22, 'p_b', 'acc-b', 'healthy', 1, X'010203');
             INSERT INTO combos (id, name, strategy) VALUES (102, 's1-cross', 'priority');
             INSERT INTO combo_targets (id, combo_id, provider_id, account_id, model_row_id, priority_order) VALUES
                (1002, 102, 'p_a', 22, 502, 1);",
        )
        .unwrap();
    }

    let plan = routing::resolve(&pool.reader(), "combo:s1-cross").unwrap();
    let err = resolve_unary_targets(
        &pool,
        plan,
        "combo:s1-cross",
        EndpointKind::Embedding,
        None,
        Instant::now(),
    )
    .unwrap_err();
    assert!(
        matches!(err, CoreError::Validation(_)),
        "cross-provider account must be skipped leaving no permitted target, got {err:?}"
    );
}
