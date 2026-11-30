use super::*;

#[test]
fn test_claude_code_provider_defaults() {
    let provider = ClaudeCodeOAuthProvider::new();
    assert_eq!(provider.name(), "claude-code");
    assert_eq!(provider.aliases(), &["claude"]);
    assert_eq!(provider.flow(), OAuthFlow::AuthorizationCodePkce);
    assert_eq!(provider.client_id(), CLAUDE_CODE_CLIENT_ID);
}

#[tokio::test]
async fn test_claude_code_build_auth_url() {
    let provider = ClaudeCodeOAuthProvider::new();
    let (url, verifier, redirect, state) = provider
        .build_auth_url("http://localhost:8787/admin/callback.html")
        .await
        .expect("build auth url");

    assert!(url.starts_with("https://claude.ai/oauth/authorize?"));
    assert!(url.contains("client_id=9d1c250a-e61b-44d9-88ed-5944d1962f5e"));
    assert!(url.contains("code_challenge="));
    assert!(url.contains("code_challenge_method=S256"));
    assert!(!verifier.is_empty());
    assert!(!state.is_empty());
    assert_eq!(redirect, CLAUDE_CODE_DEFAULT_REDIRECT_URI);
}

#[test]
fn test_claude_code_email_and_provider_specific_from_token() {
    let provider = ClaudeCodeOAuthProvider::new();
    let id_token_json = serde_json::json!({
        "email": "user@example.com",
        "account_uuid": "acc-12345",
        "organization_uuid": "org-67890",
        "scopes": ["org:create_api_key", "user:profile", "user:inference"],
    })
    .to_string();

    let token = TokenResponse {
        access_token: "sk-ant-access".into(),
        token_type: "Bearer".into(),
        expires_in: Some(3600),
        refresh_token: Some("sk-ant-refresh".into()),
        scope: Some("org:create_api_key user:profile user:inference".into()),
        id_token: Some(id_token_json),
    };

    let email = provider.email_from_token(&token);
    assert_eq!(email.as_deref(), Some("user@example.com"));

    let specific = provider.provider_specific_from_token(&token);
    assert!(specific.is_some());
    let meta: ClaudeCodeProviderMeta =
        serde_json::from_str(&specific.unwrap()).expect("parse meta");
    assert_eq!(meta.account_uuid.as_deref(), Some("acc-12345"));
    assert_eq!(meta.organization_uuid.as_deref(), Some("org-67890"));
    assert_eq!(
        meta.scopes.as_deref(),
        Some(
            &[
                "org:create_api_key".to_string(),
                "user:profile".to_string(),
                "user:inference".to_string()
            ][..]
        )
    );
}

#[test]
fn test_claude_code_exchange_payload_wire_format() {
    let payload = ClaudeCodeExchangePayload {
        grant_type: "authorization_code",
        code: "auth-code-123",
        redirect_uri: "https://platform.claude.com/oauth/code/callback",
        client_id: CLAUDE_CODE_CLIENT_ID,
        code_verifier: "pkce-verifier-abc",
        state: "state-xyz",
    };
    let serialized = serde_json::to_string(&payload).expect("serialize exchange payload");
    assert_eq!(
        serialized,
        r#"{"grant_type":"authorization_code","code":"auth-code-123","redirect_uri":"https://platform.claude.com/oauth/code/callback","client_id":"9d1c250a-e61b-44d9-88ed-5944d1962f5e","code_verifier":"pkce-verifier-abc","state":"state-xyz"}"#
    );
}

#[test]
fn test_claude_code_refresh_payload_wire_format() {
    let payload = ClaudeCodeRefreshPayload {
        client_id: CLAUDE_CODE_CLIENT_ID,
        grant_type: "refresh_token",
        refresh_token: "refresh-tok-789",
        scope: None,
    };
    let serialized = serde_json::to_string(&payload).expect("serialize refresh payload");
    assert_eq!(
        serialized,
        r#"{"client_id":"9d1c250a-e61b-44d9-88ed-5944d1962f5e","grant_type":"refresh_token","refresh_token":"refresh-tok-789"}"#
    );

    let payload_with_scope = ClaudeCodeRefreshPayload {
        client_id: CLAUDE_CODE_CLIENT_ID,
        grant_type: "refresh_token",
        refresh_token: "refresh-tok-789",
        scope: Some("user:inference user:profile"),
    };
    let serialized_with_scope =
        serde_json::to_string(&payload_with_scope).expect("serialize refresh payload with scope");
    assert_eq!(
        serialized_with_scope,
        r#"{"client_id":"9d1c250a-e61b-44d9-88ed-5944d1962f5e","grant_type":"refresh_token","refresh_token":"refresh-tok-789","scope":"user:inference user:profile"}"#
    );
}

#[test]
fn parse_claude_token_response_enforces_access_token_and_preserves_fallback_refresh() {
    // Missing access_token must return CoreError::Parse
    let missing = serde_json::json!({ "refresh_token": "rt-only" });
    let err = parse_claude_token_response(missing, None, "missing access_token in token response")
        .unwrap_err();
    assert!(
        matches!(err, CoreError::Parse(ref msg) if msg.contains("missing access_token")),
        "expected CoreError::Parse, got {err:?}"
    );

    // Omitted refresh_token preserves fallback; email_address + org uuid + default scopes populate id_token
    let resp = serde_json::json!({
        "access_token": "sk-ant-new",
        "expires_in": 3600,
        "account": { "email_address": "addr@example.com", "uuid": "acc-42" },
        "organization": { "uuid": "org-99" }
    });
    let tok = parse_claude_token_response(
        resp,
        Some("rt-preserved"),
        "missing access_token in refresh response",
    )
    .expect("parse should succeed");
    assert_eq!(tok.access_token, "sk-ant-new");
    assert_eq!(tok.refresh_token.as_deref(), Some("rt-preserved"));
    assert_eq!(tok.token_type, "Bearer");
    assert_eq!(tok.expires_in, Some(3600));

    let id_val: serde_json::Value =
        serde_json::from_str(tok.id_token.as_deref().expect("id_token")).expect("json");
    assert_eq!(id_val["email"], "addr@example.com");
    assert_eq!(id_val["account_uuid"], "acc-42");
    assert_eq!(id_val["organization_uuid"], "org-99");
    let scopes: Vec<String> = serde_json::from_value(id_val["scopes"].clone()).expect("scopes");
    assert_eq!(
        scopes,
        CLAUDE_CODE_SCOPES
            .iter()
            .map(|s| (*s).to_string())
            .collect::<Vec<_>>()
    );

    // Fallback to account.email when email_address is absent
    let resp_email = serde_json::json!({
        "access_token": "sk-ant-2",
        "account": { "email": "fallback@example.com" }
    });
    let tok2 = parse_claude_token_response(resp_email, None, "missing").expect("parse");
    let id_val2: serde_json::Value =
        serde_json::from_str(tok2.id_token.as_deref().expect("id_token")).expect("json");
    assert_eq!(id_val2["email"], "fallback@example.com");
}
