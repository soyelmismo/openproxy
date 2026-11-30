use super::*;
use base64::Engine;

#[test]
fn test_cline_auth_response_data_deserialization_and_ttl() {
    let json_data = serde_json::json!({
        "accessToken": "test_acc",
        "refreshToken": "test_ref",
        "expiresAt": (chrono::Utc::now() + chrono::Duration::seconds(3600)).to_rfc3339()
    });
    let data: ClineAuthResponseData =
        <ClineAuthResponseData as serde::Deserialize>::deserialize(&json_data)
            .expect("deserialize valid json");
    assert_eq!(data.access_token, "test_acc");
    assert_eq!(data.refresh_token.as_deref(), Some("test_ref"));
    let expires_in = super::super::parse_expires_in(data.expires_in, data.expires_at.as_deref())
        .expect("expires_in parsed");
    assert!((3590..=3600).contains(&expires_in));

    let snake_json = serde_json::json!({
        "access_token": "acc2",
        "refresh_token": "ref2",
        "expires_in": 1800u64
    });
    let data_snake: ClineAuthResponseData =
        <ClineAuthResponseData as serde::Deserialize>::deserialize(&snake_json)
            .expect("deserialize snake case");
    assert_eq!(data_snake.access_token, "acc2");
    assert_eq!(data_snake.refresh_token.as_deref(), Some("ref2"));
    assert_eq!(
        super::super::parse_expires_in(data_snake.expires_in, data_snake.expires_at.as_deref()),
        Some(1800)
    );
}

#[test]
fn test_cline_email_from_token() {
    let provider = ClineOAuthProvider::new();
    // synthetic JWT payload carrying the email
    let header = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"alg":"HS256"}"#);
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(r#"{"email":"user@example.com","name":"Test User"}"#);
    let token_str = format!("Bearer workos:{header}.{payload}.sig");
    let token = TokenResponse {
        access_token: token_str,
        token_type: "Bearer".into(),
        expires_in: None,
        refresh_token: None,
        scope: None,
        id_token: None,
    };
    assert_eq!(
        provider.email_from_token(&token).as_deref(),
        Some("user@example.com")
    );
}

#[tokio::test]
async fn test_cline_provider_metadata() {
    let provider = ClineOAuthProvider::new();
    assert_eq!(provider.name(), "cline");
    assert_eq!(provider.flow(), OAuthFlow::AuthorizationCode);
    assert!(provider.aliases().is_empty());
    assert_eq!(provider.base_url(), CLINE_DEFAULT_BASE_URL);
}

#[tokio::test]
async fn test_cline_build_auth_url() {
    let provider = ClineOAuthProvider::new();
    let redirect_uri = "http://127.0.0.1:4000/oauth/callback";
    let (url, verifier, challenge, state) = provider
        .build_auth_url(redirect_uri)
        .await
        .expect("build auth url");

    assert!(verifier.is_empty(), "Cline does not use PKCE verifier");
    assert!(challenge.is_empty(), "Cline does not use PKCE challenge");
    assert!(
        uuid::Uuid::parse_str(&state).is_ok(),
        "state must be a valid UUID v4"
    );
    assert!(
        url.starts_with("https://api.cline.bot/api/v1/auth/authorize?"),
        "URL must target Cline authorize endpoint: {url}"
    );
    assert!(url.contains("client_type=extension"));
    assert!(url.contains("callback_url=http%3A%2F%2F127.0.0.1%3A4000%2Foauth%2Fcallback"));
    assert!(url.contains("redirect_uri=http%3A%2F%2F127.0.0.1%3A4000%2Foauth%2Fcallback"));
    assert!(url.contains(&format!("state={state}")));
}

#[tokio::test]
async fn test_cline_build_auth_url_custom_base() {
    let provider = ClineOAuthProvider::with_base_url("http://localhost:9999");
    assert_eq!(provider.base_url(), "http://localhost:9999");
    let (url, _, _, _) = provider
        .build_auth_url("http://loc/cb")
        .await
        .expect("build custom base auth url");
    assert!(url.starts_with("http://localhost:9999/api/v1/auth/authorize?"));
}

#[tokio::test]
async fn test_cline_device_flow_unsupported() {
    let provider = ClineOAuthProvider::new();
    let client = Arc::new(UpstreamClient::new());
    let dev_res = provider.request_device_code(&client).await;
    assert!(dev_res.is_err());

    let poll_res = provider.poll_device_token("dev-code", &client).await;
    assert!(poll_res.is_err());
}

#[test]
fn test_cline_email_fallback_to_name() {
    let provider = ClineOAuthProvider::new();
    let header = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"alg":"HS256"}"#);
    let payload =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"name":"Developer Bob"}"#);
    let token = TokenResponse {
        access_token: format!("{header}.{payload}.sig"),
        token_type: "Bearer".into(),
        expires_in: None,
        refresh_token: None,
        scope: None,
        id_token: None,
    };
    assert_eq!(
        provider.email_from_token(&token).as_deref(),
        Some("Developer Bob")
    );
}

#[test]
fn test_cline_email_from_id_token() {
    let provider = ClineOAuthProvider::new();
    let header = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"alg":"HS256"}"#);
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(r#"{"email":"id_user@example.com"}"#);
    let token = TokenResponse {
        access_token: "non_jwt_access_token".into(),
        token_type: "Bearer".into(),
        expires_in: None,
        refresh_token: None,
        scope: None,
        id_token: Some(format!("{header}.{payload}.sig")),
    };
    assert_eq!(
        provider.email_from_token(&token).as_deref(),
        Some("id_user@example.com")
    );
}

#[test]
fn test_cline_email_invalid_tokens() {
    let provider = ClineOAuthProvider::new();
    let token = TokenResponse {
        access_token: "invalid-token".into(),
        token_type: "Bearer".into(),
        expires_in: None,
        refresh_token: None,
        scope: None,
        id_token: None,
    };
    assert_eq!(provider.email_from_token(&token), None);
}
