use super::*;
use crate::state::AppState;
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use openproxy_adapters::adapters;
use openproxy_core::providers::{self, AuthType, ProviderFormat, RateLimitScope};
use openproxy_db as core_db;
use openproxy_types::ids::ProviderId;
use parking_lot::RwLock;
use rusqlite::params;
use std::sync::Arc;
use tower::ServiceExt;

async fn make_test_app() -> (
    AppState,
    Router,
    Arc<core_db::DbPool>,
    openproxy_db::MasterKey,
    String,
) {
    let dir = openproxy_db::testing::TempDir::new("tokenize-test").expect("mkdir");
    let _ = &dir;
    let pool = Arc::new(core_db::DbPool::test_pool().expect("open"));
    let plaintext = format!("sk-tok-{}", std::process::id());
    {
        let w = pool.writer();
        let key_hash = openproxy_core::api_keys::hash_key(&plaintext);
        w.execute(
            "INSERT OR REPLACE INTO api_keys (key_hash, key_prefix, label, scopes_json, created_by) \
             VALUES (?1, ?2, 'test', '[\"chat\"]', 'tokenize-test')",
            params![key_hash, &plaintext[..plaintext.len().min(12)]],
        ).expect("insert key");
    }
    let mk = openproxy_db::MasterKey::generate().unwrap();
    let adapters_registry = Arc::new(RwLock::new(Arc::new(adapters::builtin_adapters())));
    let state = AppState::for_test(
        openproxy_core::AppConfig::default(),
        Arc::clone(&pool),
        Arc::new(mk.clone()),
        adapters_registry,
    );
    let app = Router::new()
        .merge(router(&state))
        .with_state(state.clone());
    (state, app, pool, mk, plaintext)
}

fn seed_model(
    state: &AppState,
    prov: &str,
    model: &str,
    fmt: ProviderFormat,
    auth: AuthType,
    mk: Option<&openproxy_db::MasterKey>,
) {
    let w = state.db_pool().writer();
    let pid = ProviderId::new(prov);
    let _ = providers::create(
        &w,
        providers::NewProvider {
            id: &pid,
            name: prov,
            base_url: "https://api.test.com",
            auth_type: auth,
            format: fmt,
            extra_headers_json: None,
            auto_activate_keyword: None,
            rate_limit_scope: RateLimitScope::Account,
        },
    );
    w.execute("INSERT OR REPLACE INTO models(provider_id, model_id, target_format) VALUES (?1, ?2, 'openai')", params![pid.as_str(), model]).expect("model");
    if let Some(key) = mk {
        let blob = key.encrypt("ya-test-access-token").expect("encrypt");
        w.execute("INSERT INTO accounts(provider_id, api_key_encrypted, access_token_encrypted, auth_type, health_status) VALUES (?1, X'00', ?2, 'oauth', 'healthy')", params![pid.as_str(), blob]).expect("account");
    }
}

async fn post(app: &Router, uri: &str, auth: Option<&str>, body: &str) -> axum::response::Response {
    let mut req = Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json");
    if let Some(tok) = auth {
        req = req.header("authorization", format!("Bearer {tok}"));
    }
    app.clone()
        .oneshot(req.body(Body::from(body.to_string())).expect("build"))
        .await
        .expect("send")
}

#[tokio::test]
async fn test_tokenize_provider_and_auth() {
    let (state, app, _pool, mk, key) = make_test_app().await;
    seed_model(
        &state,
        "openai",
        "gpt-x",
        ProviderFormat::Openai,
        AuthType::Bearer,
        Some(&mk),
    );

    // 501 for openai provider. Under the bare-name contract a bare name
    // resolves only as a same-named combo, so the direct model row is
    // reached through its explicit `openai/` prefix.
    let resp = post(
        &app,
        "/tokenize",
        Some(&key),
        r#"{"model":"openai/gpt-x","messages":[{"role":"user","content":"hi"}]}"#,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::NOT_IMPLEMENTED);
    let b = axum::body::to_bytes(resp.into_body(), 64 * 1024)
        .await
        .unwrap();
    let val: serde_json::Value = serde_json::from_slice(&b).unwrap();
    assert_eq!(val["error"]["code"], "not_implemented");
    assert!(
        val["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("openai"))
    );

    // 401 without auth and with bad auth
    let resp = post(
        &app,
        "/tokenize",
        None,
        r#"{"model":"gpt-x","messages":[{"role":"user","content":"hi"}]}"#,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    let resp = post(
        &app,
        "/tokenize",
        Some("invalid-key"),
        r#"{"model":"gpt-x","messages":[{"role":"user","content":"hi"}]}"#,
    )
    .await;
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    // Sanity check seed antigravity model
    seed_model(
        &state,
        "antigravity",
        "agy-x",
        ProviderFormat::Openai,
        AuthType::OAuth,
        None,
    );
    let cnt: i64 = state.db_pool().with_conn(|c| {
        c.query_row("SELECT COUNT(*) FROM providers", [], |r| r.get(0))
            .unwrap()
    });
    assert!(cnt >= 2);
}

#[tokio::test]
async fn test_tokenize_adversarial_payloads() {
    let (_state, app, _pool, _mk, key) = make_test_app().await;
    let cases = [
        (
            r#"{"messages":[{"role":"user","content":"hi"}]}"#,
            StatusCode::BAD_REQUEST,
        ),
        (
            r#"{"model":"","messages":[{"role":"user","content":"hi"}]}"#,
            StatusCode::BAD_REQUEST,
        ),
        (
            r#"{"model":"ghost","messages":[{"role":"user","content":"hi"}]}"#,
            StatusCode::NOT_FOUND,
        ),
        (
            r#"{"model":"   ","messages":[{"role":"user","content":"hi"}]}"#,
            StatusCode::BAD_REQUEST,
        ),
        (
            r#"{"model":"nonexistent","messages":[]}"#,
            StatusCode::NOT_FOUND,
        ),
    ];
    for (body, expected) in cases {
        let resp = post(&app, "/tokenize", Some(&key), body).await;
        assert!(
            resp.status() == expected
                || (expected == StatusCode::BAD_REQUEST && resp.status() == StatusCode::NOT_FOUND)
        );
    }

    // Extremely long model name
    let long_body = format!(
        r#"{{"model":"{}","messages":[{{"role":"user","content":"hi"}}]}}"#,
        "x".repeat(10000)
    );
    assert_eq!(
        post(&app, "/tokenize", Some(&key), &long_body)
            .await
            .status(),
        StatusCode::NOT_FOUND
    );

    // Malformed or non-object bodies
    for body in [
        "{ not valid json",
        r#"{"model":"x","messages":null}"#,
        "",
        "[]",
    ] {
        let resp = post(&app, "/tokenize", Some(&key), body).await;
        assert!(resp.status().is_client_error() || resp.status().is_server_error());
    }
}

#[tokio::test]
async fn test_router_builds_with_state() {
    let pool = Arc::new(core_db::DbPool::test_pool_with_prefix("tokenize-struct").expect("open"));
    let mk = openproxy_db::MasterKey::generate().unwrap();
    let adapters = Arc::new(RwLock::new(Arc::new(adapters::builtin_adapters())));
    let state = AppState::for_test(
        openproxy_core::AppConfig::default(),
        pool,
        Arc::new(mk),
        adapters,
    );
    let _app: axum::Router<AppState> = router(&state);
}

#[tokio::test]
async fn test_tokenize_enforces_rate_limit_and_concurrency_cap() {
    let (state, app, pool, _mk, key) = make_test_app().await;
    let key_hash = openproxy_core::api_keys::hash_key(&key);
    let key_id = {
        let r = pool.reader();
        openproxy_core::api_keys::get_by_hash(&r, &key_hash)
            .expect("query key")
            .expect("key exists")
            .id
    };

    // Pin the per-key concurrency cap to 1 and occupy the single slot.
    state.set_max_concurrent_per_key(1);
    let _guard = state
        .inflight_limiter()
        .try_acquire(openproxy_core::rate_limit::RateLimitKey::Key(key_id))
        .expect("first slot available");

    let body = r#"{"model":"ghost","messages":[{"role":"user","content":"hi"}]}"#;
    let resp = post(&app, "/tokenize", Some(&key), body).await;
    assert_eq!(
        resp.status(),
        StatusCode::TOO_MANY_REQUESTS,
        "POST /v1/tokenize must enforce rate_limit_middleware concurrency cap"
    );
}
