//! Unit tests for Zero Data Retention (ZDR) in `openproxy-server`.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, HeaderValue, Method, Request, StatusCode};
use bytes::Bytes;
use http_body_util::BodyExt;
use openproxy_adapters::adapters;
use openproxy_core::{AppConfig, api_keys::CreateApiKeyInput};
use openproxy_db::{DbPool, MasterKey};
use openproxy_types::{EndpointKind, OpenAIRequest, ids::ComboId};
use parking_lot::RwLock;
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::{
    middleware::{auth::ValidatedApiToken, routing::ResolvedRoute},
    router::build_router,
    services::pipeline_runner::{PipelineRunner, PrepareFromHandlerParams},
    state::AppState,
};

async fn make_state_with_admin_key() -> (AppState, String) {
    tokio::task::spawn_blocking(|| {
        let pool = DbPool::test_pool_with_prefix("openproxy-zdr-test").expect("open test pool");
        let (admin_key, admin_plaintext) = {
            let w = pool.writer();
            openproxy_core::api_keys::create(
                &w,
                CreateApiKeyInput {
                    label: Some("zdr-admin".into()),
                    scopes: vec!["manage".into(), "chat".into()],
                    ..Default::default()
                },
                "zdr_test",
            )
            .expect("create admin key")
        };
        let db_pool = Arc::new(pool);
        let master_key = Arc::new(MasterKey::generate().expect("generate master key"));
        let adapters = Arc::new(RwLock::new(Arc::new(
            Vec::<adapters::ProviderAdapterEnum>::new(),
        )));
        let mut config = AppConfig::default();
        config.server.allow_anonymous = false;
        let state = AppState::for_test(config, db_pool, master_key, adapters);
        state.cache_api_key_if_epoch(Arc::new(admin_key), state.api_key_cache_epoch());
        (state, admin_plaintext)
    })
    .await
    .expect("make_state_with_admin_key join")
}

async fn send_admin_json(
    app: &axum::Router,
    method: Method,
    uri: &str,
    token: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {token}"));
    let req_body = match body {
        Some(v) => {
            builder = builder.header("content-type", "application/json");
            Body::from(v.to_string())
        }
        None => Body::empty(),
    };
    let mut req = builder.body(req_body).expect("build request");
    req.extensions_mut()
        .insert(axum::extract::ConnectInfo(std::net::SocketAddr::from((
            [127, 0, 0, 1],
            12345,
        ))));
    let resp = app.clone().oneshot(req).await.expect("oneshot response");
    let status = resp.status();
    let bytes = resp
        .into_body()
        .collect()
        .await
        .expect("collect body")
        .to_bytes();
    let json_val: Value = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| json!({ "raw": String::from_utf8_lossy(&bytes) }));
    (status, json_val)
}

#[tokio::test]
async fn prepare_from_handler_suppresses_recording_for_zdr_key() {
    let (state, _admin_token) = make_state_with_admin_key().await;
    state.set_recording(true);
    assert!(state.is_recording());

    let zdr_key = state
        .db_pool()
        .spawn_write(|w| {
            openproxy_core::api_keys::create(
                w,
                CreateApiKeyInput {
                    label: Some("zdr-client".into()),
                    scopes: vec!["chat".into()],
                    zdr: true,
                    ..Default::default()
                },
                "zdr_test",
            )
            .map(|(k, _)| k)
        })
        .await
        .expect("create zdr key");

    let mut headers = HeaderMap::new();
    headers.insert("x-custom-trace", HeaderValue::from_static("visible-value"));

    let token = ValidatedApiToken {
        key_id: zdr_key.id,
        key: Arc::new(zdr_key),
    };
    assert!(token.is_zdr());

    let (_pipeline, prepared) = PipelineRunner::prepare_from_handler(PrepareFromHandlerParams {
        state: &state,
        headers: &headers,
        cancel_watch: None,
        auth_token: Some(token),
        resolved_route: ResolvedRoute {
            openai_req: Arc::new(OpenAIRequest {
                model: "gpt-4o".into(),
                ..Default::default()
            }),
            combo_id: ComboId(1),
            combo_override: None,
            targets_override: None,
        },
        raw_request_body: Bytes::from(
            b"{\"messages\":[{\"role\":\"user\",\"content\":\"secret\"}]}".to_vec(),
        ),
        endpoint_kind: EndpointKind::Chat,
    });

    assert!(prepared.req.zdr);
    assert!(prepared.req.request_body_json.is_none());
    assert!(prepared.req.request_headers.is_empty());

    state
        .shutdown_usage_worker()
        .await
        .expect("shutdown usage worker");
}

#[tokio::test]
async fn admin_api_keys_create_and_patch_zdr_and_reject_invalid_type() {
    let (state, admin_token) = make_state_with_admin_key().await;
    let app = build_router(state.clone());

    // Create a key with zdr: true
    let (status, created) = send_admin_json(
        &app,
        Method::POST,
        "/admin/api/keys",
        &admin_token,
        Some(json!({
            "label": "zdr-api-test",
            "scopes": ["chat"],
            "zdr": true
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create failed: {created}");
    assert_eq!(created["key"]["zdr"], json!(true));
    let key_id = created["key"]["id"].as_i64().expect("created key id");

    // Verify persisted via GET
    let (status, fetched) = send_admin_json(
        &app,
        Method::GET,
        &format!("/admin/api/keys/{key_id}"),
        &admin_token,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "get failed: {fetched}");
    assert_eq!(fetched["zdr"], json!(true));

    // Update zdr to false via PATCH
    let (status, updated) = send_admin_json(
        &app,
        Method::PATCH,
        &format!("/admin/api/keys/{key_id}"),
        &admin_token,
        Some(json!({ "zdr": false })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "patch false failed: {updated}");

    let (status, fetched_after) = send_admin_json(
        &app,
        Method::GET,
        &format!("/admin/api/keys/{key_id}"),
        &admin_token,
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "get after patch failed: {fetched_after}"
    );
    assert_eq!(fetched_after["zdr"], json!(false));

    // Reject non-boolean zdr with 400 Bad Request
    let (status, invalid_resp) = send_admin_json(
        &app,
        Method::PATCH,
        &format!("/admin/api/keys/{key_id}"),
        &admin_token,
        Some(json!({ "zdr": "yes" })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "expected 400 for non-boolean zdr, got {status}: {invalid_resp}"
    );

    state
        .shutdown_usage_worker()
        .await
        .expect("shutdown usage worker");
}

#[tokio::test]
async fn api_key_cache_epoch_rejects_stale_insert_after_invalidation() {
    let (state, _admin_token) = make_state_with_admin_key().await;

    let (mut key, _plaintext) = {
        let pool = Arc::clone(state.db_pool());
        tokio::task::spawn_blocking(move || {
            let w = pool.writer();
            openproxy_core::api_keys::create(
                &w,
                CreateApiKeyInput {
                    label: Some("zdr-epoch-test".into()),
                    scopes: vec!["chat".into()],
                    zdr: false,
                    ..Default::default()
                },
                "zdr_test",
            )
            .expect("create key")
        })
        .await
        .expect("join create key")
    };
    let hash = key.key_hash.clone();

    // Capture epoch before invalidation (simulating an in-flight DB read with stale zdr=false).
    let stale_epoch = state.api_key_cache_epoch();
    state.invalidate_api_key_cache(None);

    // Stale insert must be dropped because the epoch advanced.
    state.cache_api_key_if_epoch(Arc::new(key.clone()), stale_epoch);
    assert!(
        state.get_cached_api_key(&hash).is_none(),
        "stale key with zdr=false must not be cached after epoch invalidation"
    );

    // Fresh insert with updated zdr=true and current epoch must succeed.
    key.zdr = true;
    let fresh_epoch = state.api_key_cache_epoch();
    state.cache_api_key_if_epoch(Arc::new(key), fresh_epoch);
    let cached = state
        .get_cached_api_key(&hash)
        .expect("fresh key should be cached");
    assert!(cached.zdr, "cached key must reflect zdr=true");

    state
        .shutdown_usage_worker()
        .await
        .expect("shutdown usage worker");
}

#[test]
fn parsed_chat_request_drop_releases_and_take_bytes_clears_under_zdr() {
    use crate::middleware::auth::ParsedChatRequest;

    let req: OpenAIRequest = serde_json::from_value(json!({
        "model": "gpt-4o",
        "messages": [{"role": "user", "content": "top-secret-zdr-prompt"}]
    }))
    .expect("valid OpenAIRequest");
    let arc_req = Arc::new(req);
    let weak = Arc::downgrade(&arc_req);

    let mut parsed = ParsedChatRequest {
        parsed: arc_req,
        bytes: Bytes::from(b"{\"secret\":\"payload\"}".to_vec()),
        zdr: true,
    };
    let taken = parsed.take_bytes();
    assert_eq!(taken.as_ref(), b"{\"secret\":\"payload\"}");
    assert!(parsed.bytes.is_empty());

    // Dropping the unique ParsedChatRequest under ZDR must release the Arc cleanly.
    drop(parsed);
    assert!(
        weak.upgrade().is_none(),
        "unique OpenAIRequest Arc must be dropped and zeroized on ParsedChatRequest::drop"
    );
}

#[test]
fn prefixed_receiver_stream_drop_drains_and_closes_under_zdr() {
    use std::collections::VecDeque;
    use tokio::sync::mpsc;

    use crate::services::pipeline_runner::PrefixedReceiverStream;

    let (tx, rx) = mpsc::channel::<Bytes>(8);
    tx.try_send(Bytes::from(b"chunk-one-secret".to_vec()))
        .expect("send chunk 1");
    tx.try_send(Bytes::from(b"chunk-two-secret".to_vec()))
        .expect("send chunk 2");

    let mut prefix = VecDeque::new();
    prefix.push_back(Bytes::from(b"prefix-secret".to_vec()));
    let trailing = Bytes::from(b"trailing-secret".to_vec());

    let stream = PrefixedReceiverStream::from_parts_for_test(prefix, rx, Some(trailing), true);
    drop(stream);

    assert!(
        tx.is_closed(),
        "receiver channel must be closed and drained on ZDR drop"
    );
    assert!(
        tx.try_send(Bytes::from_static(b"after-drop")).is_err(),
        "sending after ZDR stream drop must fail"
    );
}
