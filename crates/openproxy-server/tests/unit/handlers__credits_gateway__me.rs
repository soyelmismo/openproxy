use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use openproxy_core::credits::{PlanCommerce, TierConfig, tiers};
use tower::ServiceExt;

use crate::state::AppState;

fn test_credits_config() -> openproxy_core::AppConfig {
    let mut config = openproxy_core::AppConfig::default();
    config.credits = Some(openproxy_types::config::CreditsConfig {
        rpc_url: "http://127.0.0.1:1".into(),
        usdc_address: "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913".into(),
        collector_address: "0xc46e0bb29db2c74b2ca63cd7d2b61374dadd8ce6".into(),
        payment_window_minutes: 15,
        scan_interval_secs: 5,
        ttl_days: vec![7, 15, 30],
        chain_id: 8453,
        max_block_chunk: 500,
        payment_tolerance_units: 250_000,
        ignored_transfer_senders: Vec::new(),
        rpc_fallbacks: Vec::new(),
        checkout_order_creations_per_ip: 30,
        checkout_order_window_secs: 600,
        checkout_poll_per_ip_per_min: 240,
    });
    config
}

async fn make_credits_app() -> (AppState, axum::Router, openproxy_db::testing::TempDir) {
    let dir = openproxy_db::testing::TempDir::new("credits-me-test").expect("mkdir");
    let pool =
        std::sync::Arc::new(openproxy_db::DbPool::open(&dir.join("credits-me.db")).expect("open"));
    {
        let mut w = pool.writer();
        openproxy_db::migrations::run(&mut w).expect("migrations");
    }
    let mk = openproxy_db::MasterKey::generate().unwrap();
    let adapters = std::sync::Arc::new(parking_lot::RwLock::new(std::sync::Arc::new(
        openproxy_adapters::adapters::builtin_adapters(),
    )));
    let state = AppState::for_test(
        test_credits_config(),
        pool,
        std::sync::Arc::new(mk),
        adapters,
    );
    let app = crate::handlers::credits_gateway::router(&state).with_state(state.clone());
    (state, app, dir)
}

fn seed_chat_key(state: &AppState, plaintext: &str) -> i64 {
    let w = state.db_pool().writer();
    let key_hash = openproxy_core::api_keys::hash_key(plaintext);
    w.execute(
        r#"INSERT INTO api_keys (key_hash, key_prefix, label, scopes_json, created_by) VALUES (?1, ?2, 'me-test', '["chat"]', 'me-test')"#,
        rusqlite::params![key_hash, &plaintext[..plaintext.len().min(12)]],
    )
    .expect("insert key");
    openproxy_core::api_keys::get_by_hash(&w, &key_hash)
        .expect("query key")
        .expect("key exists")
        .id
        .0
}

#[tokio::test]
async fn me_endpoints_reject_missing_and_invalid_keys_with_no_store_and_generic_error() {
    let (_state, app, _dir) = make_credits_app().await;

    let missing_resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/me/plan")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(missing_resp.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        missing_resp
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    let body = to_bytes(missing_resp.into_body(), usize::MAX)
        .await
        .unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["error"]["code"], "missing_key");

    for (method, uri) in [("GET", "/me/plan"), ("POST", "/me/rotate")] {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(uri)
                    .header("authorization", "Bearer op_live_definitely_invalid_key")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            resp.headers()
                .get(header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );
        let body = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
        let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(json["error"]["code"], "invalid_key");
        assert_eq!(json["error"]["message"], "invalid api key");
    }
}

#[tokio::test]
async fn me_rotate_invalidates_cached_key_immediately_and_activates_new_key() {
    let (state, app, _dir) = make_credits_app().await;
    let old_key = format!("op_live_me_rotate_old_{}", std::process::id());
    let _key_id = seed_chat_key(&state, &old_key);

    // Warm the in-memory API key cache via GET /me/plan.
    let warm = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/me/plan")
                .header("authorization", format!("Bearer {old_key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(warm.status(), StatusCode::OK);

    // Rotate the credential.
    let rot = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/me/rotate")
                .header("authorization", format!("Bearer {old_key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(rot.status(), StatusCode::OK);
    assert_eq!(
        rot.headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    let rot_body = to_bytes(rot.into_body(), usize::MAX).await.unwrap();
    let rot_json: serde_json::Value = serde_json::from_slice(&rot_body).unwrap();
    let new_key = rot_json["key"].as_str().expect("new key").to_string();
    assert_ne!(new_key, old_key);

    // Old key must fail immediately (cache invalidated).
    let stale = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/me/plan")
                .header("authorization", format!("Bearer {old_key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(stale.status(), StatusCode::UNAUTHORIZED);

    // New key must authenticate immediately.
    let fresh = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/me/plan")
                .header("authorization", format!("Bearer {new_key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(fresh.status(), StatusCode::OK);
}

#[tokio::test]
async fn me_buy_plan_overrides_body_key_id_and_mint_new_key_to_bearer_owner() {
    let (state, app, _dir) = make_credits_app().await;
    let owner_key = format!("op_live_me_owner_{}", std::process::id());
    let other_key = format!("op_live_me_other_{}", std::process::id());
    let owner_id = seed_chat_key(&state, &owner_key);
    let other_id = seed_chat_key(&state, &other_key);

    let tier_id = {
        let w = state.db_pool().writer();
        tiers::create(
            &w,
            "me-test-tier",
            &TierConfig::default(),
            &PlanCommerce {
                price_usd: Some(10.0),
                credit_usd: None,
                ttl_days: 30,
                stock: Some(0),
            },
        )
        .expect("create tier")
        .id
    };

    // Caller attempts to spoof another key_id and mint_new_key=true;
    // POST /me/plan must force the order target to owner_id.
    let payload = serde_json::json!({
        "tier_id": tier_id,
        "mint_new_key": true,
        "key_id": other_id,
    });
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/me/plan")
                .header("authorization", format!("Bearer {owner_key}"))
                .header("content-type", "application/json")
                .body(Body::from(payload.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    let body = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(
        json["api_key_id"], owner_id,
        "POST /me/plan must override body key_id/mint_new_key to the Bearer owner"
    );
}

#[tokio::test]
async fn me_overflow_toggle_and_payg_order_work_for_bearer_owner() {
    let (state, app, _dir) = make_credits_app().await;
    let owner_key = "op_live_payg_owner_key_test";
    let owner_id = seed_chat_key(&state, owner_key);

    // 1. Default GET /me/plan reports overflow=false and payg_balance_usd=0.0
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/me/plan")
                .header("authorization", format!("Bearer {owner_key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["payg_overflow_enabled"], false);
    assert_eq!(json["payg_balance_usd"], 0.0);

    // 2. PATCH /me/overflow toggles payg_overflow_enabled=true
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PATCH")
                .uri("/me/overflow")
                .header("authorization", format!("Bearer {owner_key}"))
                .header("content-type", "application/json")
                .body(Body::from(r#"{"enabled":true}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["payg_overflow_enabled"], true);

    // 3. GET /me/plan reflects persisted payg_overflow_enabled=true
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/me/plan")
                .header("authorization", format!("Bearer {owner_key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["payg_overflow_enabled"], true);

    // 4. POST /me/plan with amount_usd creates a PAYG order for owner_id
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/me/plan")
                .header("authorization", format!("Bearer {owner_key}"))
                .header("content-type", "application/json")
                .body(Body::from(r#"{"amount_usd":15}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = to_bytes(resp.into_body(), usize::MAX).await.unwrap();
    let json: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(json["api_key_id"], owner_id);
    assert_eq!(json["base_usd"], 15.0);
}
