use super::*;
use base64::Engine;

#[test]
fn test_codex_provider_metadata() {
    let provider = CodexOAuthProvider::new();
    assert_eq!(provider.name(), "codex");
    assert_eq!(provider.flow(), OAuthFlow::DeviceCode);
    assert!(provider.aliases().is_empty());
    assert_eq!(CLIENT_ID, "app_EMoamEEZ73f0CkXaXp7hrann");
    assert_eq!(TOKEN_URL, "https://auth.openai.com/oauth/token");
    assert_eq!(
        DEVICE_USERCODE_URL,
        "https://auth.openai.com/api/accounts/deviceauth/usercode"
    );
    assert_eq!(
        DEVICE_TOKEN_URL,
        "https://auth.openai.com/api/accounts/deviceauth/token"
    );
    assert_eq!(VERIFICATION_URI, "https://auth.openai.com/codex/device");
    assert_eq!(REDIRECT_URI, "https://auth.openai.com/deviceauth/callback");
    assert_eq!(SCOPES, &["openid", "profile", "email", "offline_access"]);
}

#[test]
fn extracts_workspace_id_from_claims() {
    let claims1 = serde_json::json!({
        "https://api.openai.com/auth.chatgpt_account_id/account_id": "acc_123",
    });
    assert_eq!(extract_workspace_id(&claims1).as_deref(), Some("acc_123"));

    let claims2 = serde_json::json!({
        "chatgpt_account_id": "acc_456",
    });
    assert_eq!(extract_workspace_id(&claims2).as_deref(), Some("acc_456"));

    let claims3 = serde_json::json!({
        "account_id": "acc_789",
    });
    assert_eq!(extract_workspace_id(&claims3).as_deref(), Some("acc_789"));

    let claims4 = serde_json::json!({
        "https://api.openai.com/auth.chatgpt_account_id": {
            "account_id": "acc_nested"
        }
    });
    assert_eq!(
        extract_workspace_id(&claims4).as_deref(),
        Some("acc_nested")
    );

    let claims5 = serde_json::json!({
        "https://api.openai.com/auth": {
            "chatgpt_account_id": "acc_real"
        }
    });
    assert_eq!(extract_workspace_id(&claims5).as_deref(), Some("acc_real"));

    let empty = serde_json::json!({ "account_id": "" });
    assert_eq!(extract_workspace_id(&empty), None);
}

#[test]
fn test_codex_provider_meta_serde() {
    let meta = CodexProviderMeta {
        workspace_id: Some("ws-alpha".into()),
    };
    let json = serde_json::to_string(&meta).expect("serialize");
    assert_eq!(json, r#"{"workspaceId":"ws-alpha"}"#);
    let back: CodexProviderMeta = serde_json::from_str(&json).expect("deserialize");
    assert_eq!(back.workspace_id.as_deref(), Some("ws-alpha"));

    let empty = CodexProviderMeta::default();
    let json_empty = serde_json::to_string(&empty).expect("serialize empty");
    assert_eq!(json_empty, "{}");
}

#[test]
fn test_usercode_response_deserialization() {
    let json1 = r#"{"device_auth_id":"da_1","user_code":"UC-123","interval":10}"#;
    let resp1: UserCodeResp = serde_json::from_str(json1).expect("parse usercode 1");
    assert_eq!(resp1.device_auth_id, "da_1");
    assert_eq!(resp1.user_code.as_deref(), Some("UC-123"));
    assert_eq!(resp1.interval.and_then(|v| v.as_u64()), Some(10));

    let json2 = r#"{"device_auth_id":"da_2","usercode":"UC-456","interval":"15"}"#;
    let resp2: UserCodeResp = serde_json::from_str(json2).expect("parse usercode 2");
    assert_eq!(resp2.device_auth_id, "da_2");
    assert_eq!(resp2.usercode.as_deref(), Some("UC-456"));

    let json_poll = r#"{"authorization_code":"ac_999","code_verifier":"cv_888"}"#;
    let poll: PollResp = serde_json::from_str(json_poll).expect("parse poll");
    assert_eq!(poll.authorization_code, "ac_999");
    assert_eq!(poll.code_verifier, "cv_888");
}

#[test]
fn test_codex_claims_and_email_from_token() {
    let provider = CodexOAuthProvider::new();

    let header = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"alg":"HS256"}"#);
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(r#"{"email":"codex_user@example.com","chatgpt_account_id":"acc_chatgpt_777"}"#);
    let id_token_jwt = format!("{header}.{payload}.sig");

    let token = TokenResponse {
        access_token: "mock-access-token".into(),
        token_type: "Bearer".into(),
        expires_in: Some(3600),
        refresh_token: Some("mock-refresh-token".into()),
        scope: None,
        id_token: Some(id_token_jwt),
    };

    assert_eq!(
        provider.email_from_token(&token).as_deref(),
        Some("codex_user@example.com")
    );
    let meta_json = provider
        .provider_specific_from_token(&token)
        .expect("workspaceId meta json");
    let meta: CodexProviderMeta = serde_json::from_str(&meta_json).expect("parse meta");
    assert_eq!(meta.workspace_id.as_deref(), Some("acc_chatgpt_777"));
}

#[tokio::test]
async fn test_codex_unsupported_flows_and_invalid_device_code() {
    let provider = CodexOAuthProvider::new();
    let client = Arc::new(UpstreamClient::new());

    assert!(provider.build_auth_url("http://loc/cb").await.is_err());
    assert!(
        provider
            .exchange_code("code", "verifier", &client, "http://loc/cb")
            .await
            .is_err()
    );

    // malformed composite device code, missing the pipe
    let invalid_poll = provider
        .poll_device_token("invalid_code_no_pipe", &client)
        .await;
    assert!(invalid_poll.is_err());
}

#[test]
fn test_codex_custom_base_url() {
    let provider = CodexOAuthProvider::with_base_url("http://127.0.0.1:7777");
    assert_eq!(
        provider.usercode_url(),
        "http://127.0.0.1:7777/api/accounts/deviceauth/usercode"
    );
    assert_eq!(
        provider.device_token_url(),
        "http://127.0.0.1:7777/api/accounts/deviceauth/token"
    );
    assert_eq!(provider.token_url(), "http://127.0.0.1:7777/oauth/token");
}
