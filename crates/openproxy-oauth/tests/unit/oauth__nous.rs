use super::*;

#[test]
fn refresh_request_carries_the_token_in_the_portal_header() {
    let req = nous_refresh_request(
        "https://portal.nousresearch.com/api/oauth/token",
        "hermes-cli",
        "rt_single_use",
    );
    assert_eq!(
        req.headers
            .get("x-nous-refresh-token")
            .and_then(|v| v.to_str().ok()),
        Some("rt_single_use"),
        "the Portal reads the grant from this header"
    );
    let body = req
        .body
        .as_deref()
        .map(|b| String::from_utf8_lossy(b).into_owned())
        .unwrap_or_default();
    assert!(body.contains("grant_type=refresh_token"), "body: {body}");
    assert!(body.contains("client_id=hermes-cli"), "body: {body}");
    assert!(body.contains("refresh_token=rt_single_use"), "body: {body}");
}

#[test]
fn provider_identity_and_flow() {
    let p = NousOAuthProvider::new();
    assert_eq!(p.name(), "nous-research");
    assert_eq!(p.aliases(), &["nous"]);
    assert_eq!(p.flow(), OAuthFlow::DeviceCode);
}

#[test]
fn endpoints_resolve_against_the_portal_base_url() {
    let p = NousOAuthProvider::new();
    assert_eq!(p.portal_base_url(), NOUS_DEFAULT_PORTAL_URL);
    assert_eq!(
        p.device_code_url(),
        "https://portal.nousresearch.com/api/oauth/device/code"
    );
    assert_eq!(
        p.token_url(),
        "https://portal.nousresearch.com/api/oauth/token"
    );
}

#[test]
fn spec_declares_the_portal_contract() {
    let spec = nous_oauth_spec();
    assert_eq!(spec.id, NOUS_OAUTH_PROVIDER);
    assert_eq!(spec.client_id_default, NOUS_DEFAULT_CLIENT_ID);
    assert_eq!(spec.scopes, &[NOUS_INFERENCE_INVOKE_SCOPE]);
    assert_eq!(spec.device_authorization_url, Some(NOUS_DEVICE_CODE_PATH));
    assert!(matches!(
        spec.request_encoding,
        OAuthRequestEncoding::FormUrlEncoded
    ));
}

#[test]
fn poll_response_classifies_rfc8628_pending_and_terminal_errors() {
    let pending = classify_nous_poll_response(
        http::StatusCode::BAD_REQUEST,
        br#"{"error":"authorization_pending"}"#,
    );
    assert!(matches!(pending, Some(Ok(None))));

    let slow_down =
        classify_nous_poll_response(http::StatusCode::BAD_REQUEST, br#"{"error":"slow_down"}"#);
    assert!(matches!(slow_down, Some(Ok(None))));

    let denied = classify_nous_poll_response(
        http::StatusCode::BAD_REQUEST,
        br#"{"error":"access_denied"}"#,
    );
    assert!(matches!(
        denied,
        Some(Err(crate::error::CoreError::Validation(ref msg))) if msg.contains("access_denied")
    ));

    let expired = classify_nous_poll_response(
        http::StatusCode::BAD_REQUEST,
        br#"{"error":"expired_token"}"#,
    );
    assert!(matches!(
        expired,
        Some(Err(crate::error::CoreError::Validation(ref msg))) if msg.contains("expired_token")
    ));
}

#[tokio::test]
async fn poll_device_token_handles_pending_slow_down_and_terminal_over_http() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn serve_once(status_line: &'static str, body: &'static str) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind local mock");
        let addr = listener.local_addr().expect("local_addr");
        tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });
        format!("http://{addr}")
    }

    let client = UpstreamClient::new();

    let base_pending = serve_once("400 Bad Request", r#"{"error":"authorization_pending"}"#).await;
    let res = NousOAuthProvider::with_base_url(base_pending)
        .poll_device_token("dev-1", &client)
        .await
        .expect("authorization_pending must return Ok(None)");
    assert!(res.is_none());

    let base_slow = serve_once("400 Bad Request", r#"{"error":"slow_down"}"#).await;
    let res = NousOAuthProvider::with_base_url(base_slow)
        .poll_device_token("dev-2", &client)
        .await
        .expect("slow_down must return Ok(None)");
    assert!(res.is_none());

    let base_denied = serve_once("400 Bad Request", r#"{"error":"access_denied"}"#).await;
    let err = NousOAuthProvider::with_base_url(base_denied)
        .poll_device_token("dev-3", &client)
        .await
        .expect_err("access_denied must return Err");
    assert!(err.to_string().contains("access_denied"));

    let base_expired = serve_once("400 Bad Request", r#"{"error":"expired_token"}"#).await;
    let err = NousOAuthProvider::with_base_url(base_expired)
        .poll_device_token("dev-4", &client)
        .await
        .expect_err("expired_token must return Err");
    assert!(err.to_string().contains("expired_token"));
}
