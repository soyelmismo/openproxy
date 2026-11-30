//! Self-service `/v1/credits/me/*` surface (Bearer = the buyer's own key).

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::json;

use super::{CheckoutOrderBody, core_failure, create_order_impl, gateway_error};
use crate::state::AppState;
use openproxy_types::ids::ApiKeyId;

/// Resolve the key making a `/me` call. Accepts the key's own Bearer token
/// (the same one used for chat) with any buyer-visible scope: a buyer never
/// needs an admin session to see their own plan or buy one. The scope list is
/// aligned with `admin/auth.rs` so `read`/`analytics` client keys work too.
pub(super) async fn me_key_id(state: &AppState, headers: &HeaderMap) -> Result<ApiKeyId, Response> {
    let Some(token) = crate::middleware::auth::extract_bearer_or_api_key_token(headers) else {
        return Err(gateway_error(
            StatusCode::UNAUTHORIZED,
            "missing_key",
            "pass your API key as Authorization: Bearer <key>",
        ));
    };
    match crate::middleware::auth::verify_key_credentials_any_scope(
        state,
        token,
        &["chat", "manage", "analytics", "read"],
    )
    .await
    {
        Ok(key) => Ok(key.id),
        Err(e) => {
            tracing::warn!(error = %e, "credits /me api key verification failed");
            Err(gateway_error(
                StatusCode::UNAUTHORIZED,
                "invalid_key",
                "invalid api key",
            ))
        }
    }
}

/// POST /v1/credits/me/rotate — self-service rotation of a leaked credential
/// (Bearer = the key being rotated). Keeps the key id, so plan, balance,
/// quotas and expiry all survive; the old plaintext stops working at once.
/// Anyone holding the CURRENT key can rotate it — that is the point: rotate
/// immediately on suspicion, the leaked copy dies. The new plaintext rides
/// once in a no-store response.
pub(super) async fn me_rotate_key(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let key_id = match me_key_id(&state, &headers).await {
        Ok(k) => k,
        Err(resp) => return resp,
    };
    let rotated = state
        .db_pool()
        .spawn_write(move |w| openproxy_core::api_keys::regenerate(w, key_id))
        .await;
    let (row, plaintext) = match rotated {
        Ok(v) => v,
        Err(e) => return core_failure("me.rotate", e),
    };
    // ROOT FIX (stale-credential window, audit A4-02): the api-key cache
    // kept the OLD hash valid for up to 60 s after rotation, so a stolen
    // key kept authenticating (and buying) right through the rotation that
    // was supposed to kill it. Drop the cache the same second, exactly like
    // the admin regenerate endpoint does.
    state.invalidate_api_key_cache(None);
    Json(json!({
        "rotated": true,
        "api_key_id": row.id.0,
        "key": plaintext,
        "prefix": row.key_prefix,
        "warning": "The previous key stopped working at once. Store the new key now — it is shown once.",
    }))
    .into_response()
}

/// The key's current plan: name, leveraged credit, remaining balance and the
/// lot's expiry. `plan` is null when the key has no tier assigned.
pub(super) async fn me_plan(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let key_id = match me_key_id(&state, &headers).await {
        Ok(k) => k,
        Err(resp) => return resp,
    };
    let plan = match state
        .db_pool()
        .spawn_read(move |r| openproxy_core::api_key_quotas::plan_status(r, key_id))
        .await
    {
        Ok(p) => p,
        Err(e) => return core_failure("me_plan", e),
    };
    Json(json!({ "plan": plan })).into_response()
}

/// Buy (or renew) a plan for the calling key.
pub(super) async fn me_buy_plan(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<CheckoutOrderBody>,
) -> Response {
    let key_id = match me_key_id(&state, &headers).await {
        Ok(k) => k,
        Err(resp) => return resp,
    };
    let mut order_req = req;
    order_req.mint_new_key = None;
    order_req.key_id = Some(key_id.0);
    create_order_impl(state, &headers, order_req, Some(key_id)).await
}

#[cfg(test)]
mod tests {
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
            checkout_order_creations_per_ip: 30,
            checkout_order_window_secs: 600,
            checkout_poll_per_ip_per_min: 240,
        });
        config
    }

    async fn make_credits_app() -> (AppState, axum::Router, openproxy_db::testing::TempDir) {
        let dir = openproxy_db::testing::TempDir::new("credits-me-test").expect("mkdir");
        let pool = std::sync::Arc::new(
            openproxy_db::DbPool::open(&dir.join("credits-me.db")).expect("open"),
        );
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
}
