//! `/admin/ws` credential contract: Bearer header or single-use ticket —
//! never a raw API key in the query string.

use super::common::*;
use crate::handlers::admin::auth::AdminIdentity;
use http_body_util::BodyExt;

/// Mirror of what `usage_stream` does before upgrading: parse the query
/// exactly like axum's `Query<UsageStreamQuery>` extractor, then run the
/// shared auth routine. (A full `oneshot` handshake is not possible here:
/// `WebSocketUpgrade` needs hyper's `OnUpgrade` extension, which only a
/// real HTTP/1.1 connection provides, so the extractor fails with 426
/// before the handler — and therefore before auth — ever runs.)
async fn ws_auth(
    state: &AppState,
    uri: &str,
    bearer: Option<&str>,
) -> Result<AdminIdentity, crate::error::ApiError> {
    let uri: axum::http::Uri = uri.parse().unwrap();
    let axum::extract::Query(q) =
        axum::extract::Query::<crate::handlers::admin::usage::UsageStreamQuery>::try_from_uri(&uri)
            .expect("query parses");
    let mut headers = HeaderMap::new();
    headers.insert("host", "127.0.0.1:8787".parse().unwrap());
    headers.insert("origin", "http://127.0.0.1:8787".parse().unwrap());
    headers.insert("upgrade", "websocket".parse().unwrap());
    if let Some(b) = bearer {
        headers.insert("authorization", format!("Bearer {b}").parse().unwrap());
    }
    let addr = "127.0.0.1:12345".parse::<std::net::SocketAddr>().unwrap();
    authenticate_admin_ws(state, &headers, q.ticket.as_deref(), Some(&addr)).await
}

fn app_for(state: &AppState) -> Router {
    crate::router::build_router(state.clone()).layer(axum::Extension(
        axum::extract::connect_info::ConnectInfo(
            "127.0.0.1:12345".parse::<std::net::SocketAddr>().unwrap(),
        ),
    ))
}

async fn mint_ticket(app: &Router, key: &str) -> String {
    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/api/ws-ticket")
                .header("Authorization", format!("Bearer {key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body = resp.into_body().collect().await.unwrap().to_bytes();
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(v["expires_in_secs"], 30);
    let ticket = v["ticket"].as_str().expect("ticket string").to_string();
    assert_eq!(ticket.len(), 32);
    assert!(ticket.bytes().all(|b| b.is_ascii_alphanumeric()));
    ticket
}

#[tokio::test]
async fn ws_ticket_endpoint_requires_manage_key() {
    let tmp = tempdir();
    let (state, _key) = make_state_with_key(tmp.path()).await;
    let app = app_for(&state);

    let resp = app
        .clone()
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/api/ws-ticket")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/api/ws-ticket")
                .header("Authorization", "Bearer not-a-real-key")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
    assert!(state.ws_tickets().is_empty());
}

#[tokio::test]
async fn ws_upgrade_accepts_ticket_once_and_rejects_replay() {
    let tmp = tempdir();
    let (state, key) = make_state_with_key(tmp.path()).await;
    let app = app_for(&state);
    let ticket = mint_ticket(&app, &key).await;
    assert_eq!(state.ws_tickets().len(), 1);

    let identity = ws_auth(&state, &format!("/admin/ws?ticket={ticket}"), None)
        .await
        .expect("fresh ticket must authenticate");
    assert!(
        identity.key_id().is_some(),
        "identity bound to the minting key"
    );
    assert!(state.ws_tickets().is_empty(), "ticket consumed on use");

    let replay = ws_auth(&state, &format!("/admin/ws?ticket={ticket}"), None).await;
    assert!(replay.is_err(), "replayed ticket must be rejected");
}

#[tokio::test]
async fn ws_upgrade_rejects_raw_key_in_query_string() {
    let tmp = tempdir();
    let (state, key) = make_state_with_key(tmp.path()).await;

    // The legacy `?token=<key>` leaked the long-lived secret into proxy
    // access logs; it must no longer authenticate anything.
    assert!(
        ws_auth(&state, &format!("/admin/ws?token={key}"), None)
            .await
            .is_err()
    );

    // …and a valid key is not a valid ticket either.
    assert!(
        ws_auth(&state, &format!("/admin/ws?ticket={key}"), None)
            .await
            .is_err()
    );

    // No credentials at all.
    assert!(ws_auth(&state, "/admin/ws", None).await.is_err());

    // Bearer header (non-browser clients) keeps working.
    let identity = ws_auth(&state, "/admin/ws", Some(&key))
        .await
        .expect("bearer header");
    assert!(identity.key_id().is_some());
}

#[tokio::test]
async fn ws_ticket_is_rejected_when_bound_key_is_revoked() {
    let tmp = tempdir();
    let (state, key) = make_state_with_key(tmp.path()).await;
    let app = app_for(&state);
    let ticket = mint_ticket(&app, &key).await;

    {
        let w = state.db_pool().writer();
        w.execute("UPDATE api_keys SET is_active = 0", [])
            .expect("revoke keys");
    }
    state.invalidate_api_key_cache(None);

    assert!(
        ws_auth(&state, &format!("/admin/ws?ticket={ticket}"), None)
            .await
            .is_err()
    );
    assert!(
        state.ws_tickets().is_empty(),
        "a failed redemption still burns the ticket"
    );
}

#[tokio::test]
async fn admin_middleware_exposes_identity_to_handlers() {
    let tmp = tempdir();
    let (state, key) = make_state_with_key(tmp.path()).await;
    let addr = "127.0.0.1:12345".parse::<std::net::SocketAddr>().unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("authorization", format!("Bearer {key}").parse().unwrap());

    let identity: AdminIdentity =
        crate::handlers::admin::auth::authenticate_admin(&state, &headers, Some(&addr))
            .await
            .expect("valid key");
    assert!(identity.key_id().is_some());
    assert_eq!(identity.remote_addr, Some(addr));
    assert!(
        identity
            .key
            .as_ref()
            .unwrap()
            .scopes
            .iter()
            .any(|s| s == "manage")
    );
}

#[tokio::test]
async fn admin_middleware_resolves_real_ip_behind_proxy() {
    let tmp = tempdir();
    let mut config = openproxy_core::AppConfig::default();
    config.server.trusted_proxies = vec!["127.0.0.1".to_string()];
    let (state, key) = make_state_with_key_and_config(tmp.path(), config).await;
    let addr = "127.0.0.1:12345".parse::<std::net::SocketAddr>().unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("authorization", format!("Bearer {key}").parse().unwrap());
    headers.insert("x-real-ip", "198.51.100.42".parse().unwrap());

    let identity: AdminIdentity =
        crate::handlers::admin::auth::authenticate_admin(&state, &headers, Some(&addr))
            .await
            .expect("valid key");
    assert_eq!(
        identity.client_ip(),
        Some("198.51.100.42".parse::<std::net::IpAddr>().unwrap())
    );
    assert_eq!(
        identity.remote_addr,
        Some(
            "198.51.100.42:12345"
                .parse::<std::net::SocketAddr>()
                .unwrap()
        )
    );
}

#[tokio::test]
async fn admin_middleware_rejects_spoofed_real_ip_from_untrusted_peer() {
    let tmp = tempdir();
    let (state, key) = make_state_with_key(tmp.path()).await;
    let untrusted_addr = "203.0.113.10:12345"
        .parse::<std::net::SocketAddr>()
        .unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("authorization", format!("Bearer {key}").parse().unwrap());
    headers.insert("x-real-ip", "1.1.1.1".parse().unwrap());

    let identity: AdminIdentity =
        crate::handlers::admin::auth::authenticate_admin(&state, &headers, Some(&untrusted_addr))
            .await
            .expect("valid key");
    // Must NOT be 1.1.1.1 — must be the actual peer IP 203.0.113.10
    assert_eq!(
        identity.client_ip(),
        Some("203.0.113.10".parse::<std::net::IpAddr>().unwrap())
    );
    assert_eq!(identity.remote_addr, Some(untrusted_addr));
}

// Asserts the client allowlist against credit surfaces (quota, orders,
// transactions): payments-only — the routes do not exist in a public build.
#[cfg(feature = "payments")]
#[tokio::test]
async fn analytics_scope_gets_client_allowlist_only() {
    // Client keys (analytics scope, no "manage") get ONLY the explicit client
    // allowlist: their own tenanted analytics, auth/me, the client-facing
    // model catalog and their own plan status. Everything operator — keys,
    // config, plan/order management, ws-ticket — stays 403, so a customer key
    // can never reach an admin route regardless of the login screen it used.
    let tmp = tempdir();
    // Credits enabled so the self-service balance/quota endpoints answer 200
    // instead of 503 (credits_disabled).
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
    let (state, _admin_key) = make_state_with_key_and_config(tmp.path(), config).await;

    let analytics_raw_key = "op_live_analytics_test_secret_key_123456";
    let key_hash = openproxy_core::api_keys::hash_key(analytics_raw_key);
    {
        let w = state.db_pool().writer();
        w.execute(
            "INSERT INTO api_keys (key_hash, key_prefix, label, scopes_json, allowed_models_json, is_active, created_at)
             VALUES (?1, 'op_live_analyt', 'Analytics Guest', '[\"analytics\"]', '[]', 1, '2026-11-05 12:00:00')",
            rusqlite::params![key_hash],
        )
        .expect("insert analytics key");
    }

    let app = app_for(&state);

    // Allowlist: identity, tenanted usage, client catalog, own credits.
    for uri in [
        "/admin/api/auth/me",
        "/admin/api/usage/summary",
        "/admin/api/formats",
        "/admin/api/models/catalog",
        "/admin/api/credits/quota",
    ] {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(uri)
                    .header("Authorization", format!("Bearer {analytics_raw_key}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "analytics key must reach the client allowlist on {uri}"
        );
    }

    // The retired prepaid surfaces are gone and unreachable for a client key:
    // there is no balance to read and no manual top-up to create.
    for (method, uri) in [
        ("GET", "/admin/api/credits/balance"),
        ("GET", "/admin/api/credits/transactions"),
        ("POST", "/admin/api/credits/topup"),
    ] {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(uri)
                    .header("Authorization", format!("Bearer {analytics_raw_key}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert!(
            resp.status() == StatusCode::FORBIDDEN || resp.status() == StatusCode::NOT_FOUND,
            "{method} {uri} must not exist for a client key, got {}",
            resp.status()
        );
    }

    // Deny by default: operator routes stay 403 for client keys.
    for (method, uri) in [
        ("GET", "/admin/api/keys"),
        ("GET", "/admin/api/config"),
        ("GET", "/admin/api/credits/orders"),
        ("POST", "/admin/api/ws-ticket"),
    ] {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(uri)
                    .header("Authorization", format!("Bearer {analytics_raw_key}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "analytics key must be rejected on {method} {uri}"
        );
    }

    let resp = app
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/admin/api/ws-ticket")
                .header("Authorization", format!("Bearer {analytics_raw_key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert!(state.ws_tickets().is_empty());
}

/// A plain customer key — the `["chat"]` scope the checkout mints — must be
/// able to sign in and read its OWN plan. It never needs `manage`: the client
/// allowlist bounds it to its identity and its credits row, and every operator
/// route stays 403.
#[cfg(feature = "payments")]
#[tokio::test]
async fn chat_scope_customer_reads_its_own_plan() {
    let tmp = tempdir();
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
    let (state, _admin_key) = make_state_with_key_and_config(tmp.path(), config).await;

    let customer_raw_key = "op_live_customer_chat_scope_secret_9876";
    let key_hash = openproxy_core::api_keys::hash_key(customer_raw_key);
    {
        let w = state.db_pool().writer();
        w.execute(
            "INSERT INTO api_keys (key_hash, key_prefix, label, scopes_json, allowed_models_json, is_active, created_at)
             VALUES (?1, 'op_live_custom', 'Customer', '[\"chat\"]', '[]', 1, '2026-11-05 12:00:00')",
            rusqlite::params![key_hash],
        )
        .expect("insert customer key");
    }

    let app = app_for(&state);

    for uri in ["/admin/api/auth/me", "/admin/api/credits/quota"] {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(uri)
                    .header("Authorization", format!("Bearer {customer_raw_key}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::OK,
            "chat-scope customer key must read {uri} without manage scope"
        );
    }

    for (method, uri) in [
        ("GET", "/admin/api/keys"),
        ("GET", "/admin/api/credits/orders"),
        ("POST", "/admin/api/ws-ticket"),
    ] {
        let resp = app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(uri)
                    .header("Authorization", format!("Bearer {customer_raw_key}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::FORBIDDEN,
            "chat-scope key must be rejected on {method} {uri}"
        );
    }
}

async fn send_raw_ws_upgrade(
    addr: std::net::SocketAddr,
    path: &str,
    host: &str,
    origin: Option<&str>,
    bearer: Option<&str>,
) -> u16 {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(addr).await.expect("connect");
    let mut req = format!(
        "GET {path} HTTP/1.1\r\n\
         Host: {host}\r\n\
         Connection: Upgrade\r\n\
         Upgrade: websocket\r\n\
         Sec-WebSocket-Version: 13\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n"
    );
    if let Some(o) = origin {
        let _ = std::fmt::Write::write_fmt(&mut req, format_args!("Origin: {o}\r\n"));
    }
    if let Some(b) = bearer {
        let _ = std::fmt::Write::write_fmt(&mut req, format_args!("Authorization: Bearer {b}\r\n"));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).await.expect("write");

    let mut buf = [0u8; 1024];
    let n = tokio::time::timeout(std::time::Duration::from_secs(5), stream.read(&mut buf))
        .await
        .expect("read timeout")
        .expect("read");
    let head = String::from_utf8_lossy(&buf[..n]);
    head.lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .expect("valid HTTP status line")
}

#[tokio::test]
async fn ws_upgrade_rejects_cswsh_external_and_loopback_on_public_host() {
    let tmp = tempdir();
    let (state, admin_key) = make_state_with_key(tmp.path()).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    let router = crate::router::build_router(state.clone());
    let server = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await;
    });

    // External origin against loopback host must be rejected with 403.
    let status_ext = send_raw_ws_upgrade(
        addr,
        "/admin/ws",
        &format!("127.0.0.1:{}", addr.port()),
        Some("https://evil.com"),
        Some(&admin_key),
    )
    .await;
    assert_eq!(status_ext, 403, "external Origin must be rejected");

    // Loopback origin against a public Host header must be rejected with 403.
    let status_pub = send_raw_ws_upgrade(
        addr,
        "/admin/ws",
        "proxy.example.com",
        Some("http://localhost:3000"),
        Some(&admin_key),
    )
    .await;
    assert_eq!(
        status_pub, 403,
        "loopback Origin against public Host must be rejected"
    );

    server.abort();
}

#[tokio::test]
async fn ws_upgrade_enforces_admin_throttle_and_allows_cached_manage_key() {
    let tmp = tempdir();
    let (state, admin_key) = make_state_with_key(tmp.path()).await;
    let app = app_for(&state);

    // Mint a ticket (also warms admin_key in the in-memory API key cache).
    let ticket = mint_ticket(&app, &admin_key).await;

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    let router = crate::router::build_router(state.clone());
    let server = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await;
    });

    // Block 127.0.0.1 in the shared admin auth failure limiter.
    let ip: std::net::IpAddr = "127.0.0.1".parse().unwrap();
    for _ in 0..20 {
        state.admin_limiter().record_failure(ip);
    }
    assert!(state.admin_limiter().is_blocked(ip));

    let host = format!("127.0.0.1:{}", addr.port());
    let origin = format!("http://{host}");

    // Blocked IP with a ticket (no cached Bearer header) gets 429.
    let status_ticket = send_raw_ws_upgrade(
        addr,
        &format!("/admin/ws?ticket={ticket}"),
        &host,
        Some(&origin),
        None,
    )
    .await;
    assert_eq!(
        status_ticket, 429,
        "blocked IP without cached Bearer gets 429"
    );

    // Blocked IP with an unknown Bearer gets 429.
    let status_bad = send_raw_ws_upgrade(
        addr,
        "/admin/ws",
        &host,
        Some(&origin),
        Some("op_live_unknown_key"),
    )
    .await;
    assert_eq!(status_bad, 429, "blocked IP with unknown Bearer gets 429");

    // Escape hatch: cached valid manage Bearer upgrades cleanly (101).
    let status_good =
        send_raw_ws_upgrade(addr, "/admin/ws", &host, Some(&origin), Some(&admin_key)).await;
    assert_eq!(
        status_good, 101,
        "cached valid manage Bearer must pass admin_throttle_allows and upgrade"
    );

    server.abort();
}
