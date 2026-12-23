//! Tests for River Pilot data-sharing endpoints
//! (`/admin/api/oauth/river-pilot/sharing`).
//!
//! They drive the axum router against a real loopback TCP mock that plays
//! River: GET returns the sharing state, PUT records the answer body. The
//! account is a real OAuth row in a migrated temp DB, so token decryption and
//! the provider/type guards run exactly as in production.

use super::*;
use crate::handlers::admin::proxies::tests::create_test_state;
use openproxy_core::accounts as core_accounts;
use tokio::io::{AsyncReadExt, AsyncWriteExt};


/// Sets an env var for one test and restores it on drop. Callers hold
/// `RIVER_ENV_LOCK` so the override cannot leak into a sibling test.
struct EnvGuard {
    key: &'static str,
    prev: Option<String>,
}

impl EnvGuard {
    fn set(key: &'static str, value: &str) -> Self {
        let prev = std::env::var(key).ok();
        unsafe { std::env::set_var(key, value) };
        Self { key, prev }
    }
}

impl Drop for EnvGuard {
    fn drop(&mut self) {
        match &self.prev {
            Some(v) => unsafe { std::env::set_var(self.key, v) },
            None => unsafe { std::env::remove_var(self.key) },
        }
    }
}

async fn request(
    app: &axum::Router,
    method: &str,
    uri: &str,
    body: Option<serde_json::Value>,
) -> (http::StatusCode, serde_json::Value) {
    use tower::ServiceExt;
    let mut builder = axum::http::Request::builder().method(method).uri(uri);
    let body = match body {
        Some(v) => {
            builder = builder.header("content-type", "application/json");
            axum::body::Body::from(v.to_string())
        }
        None => axum::body::Body::empty(),
    };
    let resp = app
        .clone()
        .oneshot(builder.body(body).expect("request"))
        .await
        .expect("oneshot");
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), 256 * 1024)
        .await
        .expect("body");
    let json = serde_json::from_slice(&bytes).unwrap_or_default();
    (status, json)
}

/// Serializes the env-var-based upstream override across these tests.
static RIVER_ENV_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

struct RiverMock {
    addr: std::net::SocketAddr,
    seen: std::sync::Arc<parking_lot::Mutex<Vec<String>>>,
    task: tokio::task::JoinHandle<()>,
}

/// Loopback mock of `services.river.ai/river-pilot`: answers GET with
/// `get` and PUT with `put`, recording every raw request.
async fn river_mock_with(
    get: (u16, String),
    put: (u16, String),
) -> RiverMock {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock");
    let addr = listener.local_addr().expect("addr");
    let seen = std::sync::Arc::new(parking_lot::Mutex::new(Vec::new()));
    let seen_task = std::sync::Arc::clone(&seen);
    let task = tokio::spawn(async move {
        while let Ok((mut tcp, _)) = listener.accept().await {
            let get = get.clone();
            let put = put.clone();
            let seen = std::sync::Arc::clone(&seen_task);
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 2048];
                // Read headers, then the body promised by Content-Length. The
                // timeout keeps a half-closed or keep-alive client from leaving
                // this task parked for the whole test runtime.
                let read_head = async {
                    loop {
                        let n = match tcp.read(&mut chunk).await {
                            Ok(0) | Err(_) => return false,
                            Ok(n) => n,
                        };
                        buf.extend_from_slice(&chunk[..n]);
                        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
                            return true;
                        }
                    }
                };
                if !matches!(
                    tokio::time::timeout(std::time::Duration::from_secs(5), read_head).await,
                    Ok(true)
                ) {
                    return;
                }
                let head_end = buf
                    .windows(4)
                    .position(|w| w == b"\r\n\r\n")
                    .map(|p| p + 4)
                    .unwrap_or(buf.len());
                let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
                let content_length = head
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        k.eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                while buf.len() < head_end + content_length {
                    let n = match tcp.read(&mut chunk).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => n,
                    };
                    buf.extend_from_slice(&chunk[..n]);
                }
                let request = String::from_utf8_lossy(&buf).into_owned();
                seen.lock().push(request.clone());
                let (status, body) = if request.starts_with("PUT ") { &put } else { &get };
                let reason = match status {
                    200 => "OK",
                    400 => "Bad Request",
                    403 => "Forbidden",
                    500 => "Internal Server Error",
                    _ => "Status",
                };
                let resp = format!(
                    "HTTP/1.1 {status} {reason}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = tcp.write_all(resp.as_bytes()).await;
                let _ = tcp.shutdown().await;
            });
        }
    });
    RiverMock { addr, seen, task }
}

/// Convenience: both GET and PUT answer 200 with the given state bodies.
async fn river_mock(get_body: String, put_body: String) -> RiverMock {
    river_mock_with((200, get_body), (200, put_body)).await
}

fn sharing_state_body(enabled: bool, offered: bool) -> String {
    serde_json::json!({
        "offered": offered,
        "required": true,
        "enabled": enabled,
        "version": 7,
        "revision": 3,
        "epoch": "ep-1",
        "account": "acct-9",
        "email": "river@example.com",
        "title": "Share usage with River",
        "disclosure": "Prompts are shared to unlock free models.",
        "policy_url": "https://river.example/policy",
        "offer": null
    })
    .to_string()
}

async fn seed_account(state: &AppState, provider: &str, oauth: bool) -> i64 {
    {
        let w = state.db_pool().writer();
        w.execute(
            "INSERT OR IGNORE INTO providers (id, name, base_url, auth_type, format) \
             VALUES ('river-pilot', 'River', 'https://services.river.ai/river-pilot/v1', 'oauth', 'mixed')",
            [],
        )
        .expect("seed river-pilot provider");
        w.execute(
            "INSERT OR IGNORE INTO providers (id, name, base_url, auth_type, format) \
             VALUES ('river', 'River API', 'https://api.river.ai/v1', 'bearer', 'openai')",
            [],
        )
        .expect("seed river provider");
    }
    let mk = state.master_key();
    let account_id = {
        let w = state.db_pool().writer();
        core_accounts::create(&w, &ProviderId::new(provider), None, mk.as_ref(), None, 10, None)
            .expect("create account")
    };
    if oauth {
        let w = state.db_pool().writer();
        core_accounts::store_oauth_tokens(
            &w,
            account_id,
            mk.as_ref(),
            core_accounts::StoreOAuthTokensParams {
                access_token: "at_river_test",
                refresh_token: Some("rt_river_test"),
                token_type: "Bearer",
                expires_at: Some("2099-01-01T00:00:00Z"),
                scope: None,
                provider_specific: None,
                email: Some("river@example.com"),
            },
        )
        .expect("store oauth tokens");
    }
    account_id.0
}

fn sharing_app(state: &AppState) -> axum::Router {
    axum::Router::new()
        .nest("/oauth", crate::handlers::admin::oauth::router())
        .with_state(state.clone())
}

#[tokio::test]
async fn get_sharing_returns_rivers_own_state_for_the_oauth_account() {
    let _lock = RIVER_ENV_LOCK.lock().await;
    let (state, _dir) = create_test_state().await;
    let mock = river_mock(sharing_state_body(false, true), String::new()).await;
    let _env = EnvGuard::set(
        "OPENPROXY_RIVER_OAUTH_BASE_URL",
        &format!("http://{}/river-pilot", mock.addr),
    );
    let account = seed_account(&state, "river-pilot", true).await;

    let app = sharing_app(&state);
    let (status, body) = request(
        &app,
        "GET",
        &format!("/oauth/river-pilot/sharing?account_id={account}"),
        None,
    )
    .await;
    assert_eq!(status, http::StatusCode::OK, "{body}");
    assert_eq!(body["offered"], true);
    assert_eq!(body["enabled"], false);
    assert_eq!(body["title"], "Share usage with River");
    assert_eq!(body["version"], 7);
    assert_eq!(body["answerable"], true);

    let seen = mock.seen.lock().clone();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert!(seen[0].starts_with("GET /river-pilot/v1/account/sharing "), "{}", seen[0]);
    let auth: Vec<&str> = seen[0]
        .lines()
        .filter(|l| l.to_ascii_lowercase().starts_with("authorization:"))
        .collect();
    assert_eq!(auth.len(), 1, "{}", seen[0]);
    let (name, value) = auth[0].split_once(':').expect("header colon");
    assert_eq!(name.trim().to_ascii_lowercase(), "authorization");
    assert_eq!(value.trim(), "Bearer at_river_test");
}

#[tokio::test]
async fn put_sharing_sends_the_users_answer_echoing_version_epoch_and_account() {
    let _lock = RIVER_ENV_LOCK.lock().await;
    let (state, _dir) = create_test_state().await;
    let mock = river_mock(
        sharing_state_body(false, true),
        sharing_state_body(true, true),
    )
    .await;
    let _env = EnvGuard::set(
        "OPENPROXY_RIVER_OAUTH_BASE_URL",
        &format!("http://{}/river-pilot", mock.addr),
    );
    let account = seed_account(&state, "river-pilot", true).await;

    let app = sharing_app(&state);
    let (status, body) = request(
        &app,
        "PUT",
        "/oauth/river-pilot/sharing",
        Some(serde_json::json!({"account_id": account, "enabled": true, "version": 7, "epoch": "ep-1", "account": "acct-9"})),
    )
    .await;
    assert_eq!(status, http::StatusCode::OK, "{body}");
    assert_eq!(body["enabled"], true);

    let seen = mock.seen.lock().clone();
    assert_eq!(seen.len(), 2, "GET then PUT expected: {seen:?}");
    let put = seen.iter().find(|r| r.starts_with("PUT ")).expect("PUT sent");
    assert!(put.starts_with("PUT /river-pilot/v1/account/sharing "), "{put}");
    let body_text = put.split_once("\r\n\r\n").map(|(_, b)| b).unwrap_or("");
    let sent: serde_json::Value = serde_json::from_str(body_text).expect("json PUT body");
    assert_eq!(
        sent,
        serde_json::json!({"enabled": true, "version": 7, "epoch": "ep-1", "account": "acct-9"})
    );
}

#[tokio::test]
async fn put_sharing_refuses_when_river_does_not_offer_sharing() {
    let _lock = RIVER_ENV_LOCK.lock().await;
    let (state, _dir) = create_test_state().await;
    let mock = river_mock(sharing_state_body(false, false), String::new()).await;
    let _env = EnvGuard::set(
        "OPENPROXY_RIVER_OAUTH_BASE_URL",
        &format!("http://{}/river-pilot", mock.addr),
    );
    let account = seed_account(&state, "river-pilot", true).await;

    let app = sharing_app(&state);
    let (status, body) = request(
        &app,
        "PUT",
        "/oauth/river-pilot/sharing",
        Some(serde_json::json!({"account_id": account, "enabled": true, "version": 7, "epoch": "ep-1", "account": "acct-9"})),
    )
    .await;
    assert_eq!(status, http::StatusCode::BAD_REQUEST, "{body}");
    assert!(
        mock.seen.lock().iter().all(|r| r.starts_with("GET ")),
        "no PUT may reach River when nothing is offered: {:?}",
        mock.seen.lock()
    );
}

#[tokio::test]
async fn sharing_refuses_other_providers_and_api_key_accounts() {
    let _lock = RIVER_ENV_LOCK.lock().await;
    let (state, _dir) = create_test_state().await;
    // An account of the sibling api-key provider (`river`) and a non-OAuth
    // account of the sharing provider itself: the second one is what exercises
    // the auth_type guard, the first one the provider guard.
    let other_provider_account = seed_account(&state, "river", false).await;
    let api_key_on_sharing_provider = seed_account(&state, "river-pilot", false).await;
    let app = sharing_app(&state);

    let (status, body) = request(&app, "GET", "/oauth/river/sharing?account_id=1", None).await;
    assert_eq!(status, http::StatusCode::BAD_REQUEST, "only river-pilot has sharing");
    assert!(
        body["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("has no data-sharing settings")),
        "{body}"
    );

    let (status, body) = request(
        &app,
        "GET",
        &format!("/oauth/river-pilot/sharing?account_id={other_provider_account}"),
        None,
    )
    .await;
    assert_eq!(status, http::StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("belongs to provider 'river'")),
        "{body}"
    );

    let (status, body) = request(
        &app,
        "GET",
        &format!("/oauth/river-pilot/sharing?account_id={api_key_on_sharing_provider}"),
        None,
    )
    .await;
    assert_eq!(status, http::StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("API key")),
        "the auth_type guard must be the one that rejects this account: {body}"
    );

    let (status, body) = request(
        &app,
        "GET",
        "/oauth/river-pilot/sharing?account_id=999999",
        None,
    )
    .await;
    assert_eq!(status, http::StatusCode::NOT_FOUND, "{body}");

    let (status, body) = request(&app, "GET", "/oauth/river-pilot/sharing", None).await;
    assert_eq!(status, http::StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("account_id")),
        "{body}"
    );

    // A PUT without the boolean answer never reaches a handler stage.
    let (status, body) = request(
        &app,
        "PUT",
        "/oauth/river-pilot/sharing",
        Some(serde_json::json!({"account_id": api_key_on_sharing_provider, "enabled": "yes"})),
    )
    .await;
    assert_eq!(status, http::StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("enabled")),
        "{body}"
    );
}

#[tokio::test]
async fn get_sharing_propagates_rivers_refusal_status_and_body() {
    let _lock = RIVER_ENV_LOCK.lock().await;
    let (state, _dir) = create_test_state().await;
    let mock = river_mock_with(
        (403, r#"{"error":{"code":"not_allowed","message":"account is not allowed"}}"#.to_string()),
        (403, String::new()),
    )
    .await;
    let _env = EnvGuard::set(
        "OPENPROXY_RIVER_OAUTH_BASE_URL",
        &format!("http://{}/river-pilot", mock.addr),
    );
    let account = seed_account(&state, "river-pilot", true).await;
    let app = sharing_app(&state);

    let (status, body) = request(
        &app,
        "GET",
        &format!("/oauth/river-pilot/sharing?account_id={account}"),
        None,
    )
    .await;
    assert_eq!(status, http::StatusCode::FORBIDDEN, "upstream status must survive: {body}");
    let rendered = body.to_string();
    assert!(rendered.contains("not_allowed"), "{rendered}");
    assert!(
        !rendered.contains("at_river_test"),
        "the account token must never leak: {rendered}"
    );
}

#[tokio::test]
async fn get_sharing_reports_a_non_state_answer_as_an_upstream_fault() {
    let _lock = RIVER_ENV_LOCK.lock().await;
    let (state, _dir) = create_test_state().await;
    let mock = river_mock("<html>not json</html>".to_string(), String::new()).await;
    let _env = EnvGuard::set(
        "OPENPROXY_RIVER_OAUTH_BASE_URL",
        &format!("http://{}/river-pilot", mock.addr),
    );
    let account = seed_account(&state, "river-pilot", true).await;
    let app = sharing_app(&state);

    let (status, body) = request(
        &app,
        "GET",
        &format!("/oauth/river-pilot/sharing?account_id={account}"),
        None,
    )
    .await;
    // River answered 200 with something that is not a state: a bad gateway,
    // not a 500, and no HTML is echoed back.
    assert_eq!(status, http::StatusCode::BAD_GATEWAY, "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("river sharing response is not a state")),
        "{body}"
    );
    assert!(!body.to_string().contains("<html>"), "{body}");
}

#[tokio::test]
async fn put_sharing_reports_changed_when_river_moved_since_the_user_looked() {
    let _lock = RIVER_ENV_LOCK.lock().await;
    let (state, _dir) = create_test_state().await;
    // River now holds version 8 (new wording): the answer named version 7.
    let newer = serde_json::json!({
        "offered": true,
        "enabled": false,
        "version": 8,
        "epoch": "ep-2",
        "account": "acct-9",
        "title": "Updated River wording",
        "disclosure": "New disclosure text.",
        "policy_url": "https://river.example/policy",
    })
    .to_string();
    let mock = river_mock(newer, sharing_state_body(true, true)).await;
    let _env = EnvGuard::set(
        "OPENPROXY_RIVER_OAUTH_BASE_URL",
        &format!("http://{}/river-pilot", mock.addr),
    );
    let account = seed_account(&state, "river-pilot", true).await;
    let app = sharing_app(&state);

    let (status, body) = request(
        &app,
        "PUT",
        "/oauth/river-pilot/sharing",
        Some(serde_json::json!({
            "account_id": account,
            "enabled": true,
            "version": 7,
            "epoch": "ep-1",
            "account": "acct-9"
        })),
    )
    .await;
    assert_eq!(status, http::StatusCode::OK, "{body}");
    assert_eq!(body["changed"], true, "{body}");
    assert_eq!(body["enabled"], false, "nothing was accepted: {body}");
    assert_eq!(body["version"], 8);
    assert_eq!(body["title"], "Updated River wording");
    assert!(
        mock.seen.lock().iter().all(|r| r.starts_with("GET ")),
        "a stale answer must never be forwarded: {:?}",
        mock.seen.lock()
    );
}

#[tokio::test]
async fn put_sharing_propagates_rivers_refusal_of_the_answer() {
    let _lock = RIVER_ENV_LOCK.lock().await;
    let (state, _dir) = create_test_state().await;
    let mock = river_mock_with(
        (200, sharing_state_body(false, true)),
        (400, r#"{"error":{"code":"invalid_version","message":"stale state"}}"#.to_string()),
    )
    .await;
    let _env = EnvGuard::set(
        "OPENPROXY_RIVER_OAUTH_BASE_URL",
        &format!("http://{}/river-pilot", mock.addr),
    );
    let account = seed_account(&state, "river-pilot", true).await;
    let app = sharing_app(&state);

    let (status, body) = request(
        &app,
        "PUT",
        "/oauth/river-pilot/sharing",
        Some(serde_json::json!({"account_id": account, "enabled": true, "version": 7, "epoch": "ep-1", "account": "acct-9"})),
    )
    .await;
    assert_eq!(status, http::StatusCode::BAD_REQUEST, "{body}");
    let rendered = body.to_string();
    assert!(rendered.contains("invalid_version"), "{rendered}");
}
