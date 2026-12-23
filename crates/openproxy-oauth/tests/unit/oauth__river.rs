use super::*;

#[test]
fn river_provider_identity_and_flow() {
    let p = RiverOAuthProvider::new();
    assert_eq!(p.name(), "river-pilot");
    assert_eq!(p.flow(), OAuthFlow::AuthorizationCodePkce);
}

/// Contract through the public enum: the River variant must delegate
/// `supports_refresh()` and `access_tokens_expire()` to `true` so the refresh
/// scheduler keeps running for river accounts.
#[test]
fn river_enum_delegates_refresh_and_expiry_capabilities() {
    use crate::oauth::OAuthProviderEnum;
    let river = OAuthProviderEnum::builtin_providers()
        .into_iter()
        .find(|p| p.name() == "river-pilot")
        .expect("river builtin provider registered");
    assert!(river.supports_refresh(), "river must support refresh");
    assert!(river.access_tokens_expire(), "river access tokens expire");
    let direct = OAuthProviderEnum::River(RiverOAuthProvider::new());
    assert!(direct.supports_refresh());
    assert!(direct.access_tokens_expire());
}

#[test]
fn river_endpoints_resolve_against_the_service_base() {
    let p = RiverOAuthProvider::new();
    assert_eq!(
        p.authorize_url(),
        "https://services.river.ai/river-pilot/oauth/authorize"
    );
    assert_eq!(
        p.token_url(),
        "https://services.river.ai/river-pilot/oauth/token"
    );
    let custom = RiverOAuthProvider::with_base_url("http://127.0.0.1:9/rp/");
    assert_eq!(custom.token_url(), "http://127.0.0.1:9/rp/oauth/token");
}

#[test]
fn river_loopback_redirect_keeps_port_and_uses_the_allowed_path() {
    assert_eq!(
        river_loopback_redirect("http://localhost:8787/admin/callback.html"),
        "http://127.0.0.1:8787/auth/callback"
    );
    assert_eq!(
        river_loopback_redirect("http://127.0.0.1:49152/admin/callback.html"),
        "http://127.0.0.1:49152/auth/callback"
    );
    assert_eq!(
        river_loopback_redirect("https://proxy.example.com/admin/callback.html"),
        "http://127.0.0.1:8787/auth/callback"
    );
    assert_eq!(
        river_loopback_redirect(""),
        "http://127.0.0.1:8787/auth/callback"
    );
}

/// Edge cases of the port extraction, pinned to the current fallback to 8787
/// whenever the candidate port is missing or non-numeric.
#[test]
fn river_loopback_redirect_falls_back_to_default_port_on_odd_inputs() {
    // Non-numeric port is rejected by the `all(is_ascii_digit)` filter.
    assert_eq!(
        river_loopback_redirect("http://localhost:abc/admin/callback.html"),
        "http://127.0.0.1:8787/auth/callback"
    );
    // IPv6 literal with a numeric port: the last `:` yields `9000`, so the port
    // is preserved and the host is rewritten to 127.0.0.1.
    assert_eq!(
        river_loopback_redirect("http://[::1]:9000/admin/callback.html"),
        "http://127.0.0.1:9000/auth/callback"
    );
    // Bare IPv6 literal without a port: the last `:` yields `1]`, which is not
    // numeric, so the default port 8787 is used.
    assert_eq!(
        river_loopback_redirect("http://[::1]/admin/callback.html"),
        "http://127.0.0.1:8787/auth/callback"
    );
}

#[tokio::test]
async fn river_build_auth_url_carries_pkce_state_and_loopback_redirect() {
    let p = RiverOAuthProvider::with_base_url("https://river.test/rp");
    let (url, verifier, redirect, state) = p
        .build_auth_url("http://localhost:8787/admin/callback.html")
        .await
        .expect("auth url");

    assert!(url.starts_with("https://river.test/rp/oauth/authorize?"));
    assert!(verifier.len() >= 43);
    assert_eq!(redirect, "http://127.0.0.1:8787/auth/callback");
    assert_eq!(state.len(), 32);
    let challenge = code_challenge_s256(&verifier);

    let query = url.split_once('?').map(|(_, q)| q).unwrap_or_default();
    assert!(query.contains("response_type=code"));
    assert!(query.contains("client_id=river-pilot"));
    assert!(query.contains("code_challenge_method=S256"));
    assert!(query.contains(format!("code_challenge={challenge}").as_str()));
    assert!(query.contains(&format!("state={state}")));
    assert!(query.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A8787%2Fauth%2Fcallback"));
}

const MOCK_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
const MOCK_MAX_REQUEST_BYTES: usize = 64 * 1024;

/// Byte offset right after the CRLFCRLF that terminates the request head.
fn find_header_end(raw: &[u8]) -> Option<usize> {
    raw.windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|pos| pos + 4)
}

/// Read `Content-Length` from the request head (case-insensitive header name).
fn parse_content_length(head: &str) -> usize {
    head.lines()
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.trim().eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.trim().parse::<usize>().ok())
        .unwrap_or(0)
}

/// Mock token endpoint: reads the full request (headers then body per
/// `Content-Length`) with a bounded timeout, and only then replies.
async fn spawn_mock_token_server(
    status_line: &'static str,
    body: &'static str,
) -> (String, tokio::task::JoinHandle<String>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock");
    let addr = listener.local_addr().expect("local_addr");
    let handle = tokio::spawn(async move {
        let Ok((mut stream, _)) = listener.accept().await else {
            return String::new();
        };
        let mut raw: Vec<u8> = Vec::new();
        let mut chunk = [0u8; 4096];

        let header_end = loop {
            if let Some(pos) = find_header_end(&raw) {
                break pos;
            }
            assert!(
                raw.len() < MOCK_MAX_REQUEST_BYTES,
                "mock: request headers exceed {MOCK_MAX_REQUEST_BYTES} bytes"
            );
            let read = tokio::time::timeout(MOCK_READ_TIMEOUT, stream.read(&mut chunk))
                .await
                .expect("mock: timeout waiting for request headers")
                .unwrap_or(0);
            assert!(read > 0, "mock: connection closed before request headers");
            raw.extend_from_slice(&chunk[..read]);
        };

        let head = String::from_utf8_lossy(&raw[..header_end]).into_owned();
        let content_length = parse_content_length(&head);
        let total = header_end + content_length;
        assert!(
            total <= MOCK_MAX_REQUEST_BYTES,
            "mock: request of {total} bytes exceeds {MOCK_MAX_REQUEST_BYTES}"
        );

        while raw.len() < total {
            let read = tokio::time::timeout(MOCK_READ_TIMEOUT, stream.read(&mut chunk))
                .await
                .expect("mock: timeout waiting for request body")
                .unwrap_or(0);
            assert!(read > 0, "mock: connection closed before request body");
            raw.extend_from_slice(&chunk[..read]);
        }
        let request = String::from_utf8_lossy(&raw[..total]).into_owned();

        let resp = format!(
            "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(resp.as_bytes()).await;
        let _ = stream.shutdown().await;
        request
    });
    (format!("http://{addr}"), handle)
}

#[test]
fn river_device_name_is_the_short_hostname() {
    let device = river_device_name();
    assert!(!device.trim().is_empty());
    assert!(!device.contains('.'), "River gets the short hostname: {device}");
    assert_eq!(device, device.trim());
}

#[tokio::test]
async fn river_exchange_code_posts_form_encoded_grant_with_verifier() {
    let (base, handle) = spawn_mock_token_server(
        "200 OK",
        r#"{"access_token":"at-river","refresh_token":"rt-river","token_type":"Bearer","expires_in":3600}"#,
    )
    .await;
    let p = RiverOAuthProvider::with_base_url(&base);
    let upstream = Arc::new(UpstreamClient::new());

    let token = p
        .exchange_code(
            "code-abc",
            "verifier-123",
            &upstream,
            "http://127.0.0.1:8787/auth/callback",
        )
        .await
        .expect("exchange");

    assert_eq!(token.access_token, "at-river");
    assert_eq!(token.refresh_token.as_deref(), Some("rt-river"));
    assert_eq!(token.expires_in, Some(3600));

    let request = handle.await.expect("mock join");
    let lower = request.to_ascii_lowercase();
    assert!(lower.contains("post /oauth/token"));
    assert!(lower.contains("application/x-www-form-urlencoded"));
    // Body was actually read in full, not just the headers.
    assert!(lower.contains("content-length:"));
    assert!(request.contains("grant_type=authorization_code"));
    assert!(request.contains("code=code-abc"));
    assert!(request.contains("code_verifier=verifier-123"));
    assert!(request.contains("client_id=river-pilot"));
    assert!(request.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A8787%2Fauth%2Fcallback"));
    assert!(
        request.contains(&format!("device_name={}", river_device_name())),
        "River refuses a sign-in without the computer name: {request}"
    );
    assert!(
        request
            .to_ascii_lowercase()
            .contains(&format!("user-agent: {}", river_user_agent()).to_ascii_lowercase()),
        "River must see the River Pilot client user agent: {request}"
    );
}

#[tokio::test]
async fn river_refresh_token_posts_refresh_grant() {
    let (base, handle) = spawn_mock_token_server(
        "200 OK",
        r#"{"access_token":"at-2","refresh_token":"rt-2","token_type":"Bearer","expires_in":7200}"#,
    )
    .await;
    let p = RiverOAuthProvider::with_base_url(&base);
    let upstream = Arc::new(UpstreamClient::new());
    let conn = Arc::new(parking_lot::Mutex::new(
        rusqlite::Connection::open_in_memory().expect("mem db"),
    ));

    let token = p
        .refresh_token("rt-old", &upstream, AccountId(1), DbRef::Shared(&conn))
        .await
        .expect("refresh");

    assert_eq!(token.access_token, "at-2");
    assert_eq!(token.refresh_token.as_deref(), Some("rt-2"));

    let request = handle.await.expect("mock join");
    assert!(request.contains("grant_type=refresh_token"));
    assert!(request.contains("refresh_token=rt-old"));
    assert!(request.contains("client_id=river-pilot"));
    assert!(
        request.contains(&format!("device_name={}", river_device_name())),
        "River refuses a renewal without the computer name: {request}"
    );
}

#[tokio::test]
async fn river_exchange_surfaces_upstream_refusal() {
    let (base, _handle) = spawn_mock_token_server(
        "400 Bad Request",
        r#"{"error":"invalid_grant","error_description":"The code is not valid."}"#,
    )
    .await;
    let p = RiverOAuthProvider::with_base_url(&base);
    let upstream = Arc::new(UpstreamClient::new());

    let err = p
        .exchange_code(
            "bad-code",
            "verifier",
            &upstream,
            "http://127.0.0.1:8787/auth/callback",
        )
        .await
        .expect_err("must fail");
    match &err {
        CoreError::UpstreamError {
            status,
            provider,
            body,
            ..
        } => {
            assert_eq!(*status, 400, "err={err:?}");
            assert_eq!(provider.as_str(), "river-pilot", "err={err:?}");
            assert!(
                body.contains("invalid_grant"),
                "body must carry the upstream error: {body}"
            );
        }
        other => panic!("expected CoreError::UpstreamError, got {other:?}"),
    }
}
