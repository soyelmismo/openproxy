use super::*;

#[test]
fn test_clean_eac_auth_root() {
    assert_eq!(
        clean_eac_auth_root("https://ourfreemodel.beichenapi.com/eac/v1"),
        "https://ourfreemodel.beichenapi.com/eac"
    );
    assert_eq!(
        clean_eac_auth_root("https://ourfreemodel.beichenapi.com/eac/v1/"),
        "https://ourfreemodel.beichenapi.com/eac"
    );
    assert_eq!(
        clean_eac_auth_root("https://ourfreemodel.beichenapi.com/eac"),
        "https://ourfreemodel.beichenapi.com/eac"
    );
    assert_eq!(
        clean_eac_auth_root("https://ourfreemodel.beichenapi.com/eac/"),
        "https://ourfreemodel.beichenapi.com/eac"
    );
}

#[test]
fn test_eac_provider_basics() {
    let provider = EacOAuthProvider::new();
    assert_eq!(provider.name(), "eac");
    assert_eq!(provider.aliases(), &["eac-gateway", "ofm"]);
    assert_eq!(provider.flow(), OAuthFlow::DeviceCode);
}

#[test]
fn test_eac_metadata_and_email_extraction() {
    let provider = EacOAuthProvider::new();
    let meta = EacAccountMeta {
        login: "octocat".into(),
        avatar: "https://github.com/images/octocat.png".into(),
        auth_provider: "github".into(),
    };

    let id_token = serde_json::to_string(&meta).unwrap();
    let token = TokenResponse {
        access_token: "user-token-xyz".into(),
        token_type: "Bearer".into(),
        expires_in: Some(31_536_000),
        refresh_token: None,
        scope: None,
        id_token: Some(id_token.clone()),
    };

    assert_eq!(
        provider.provider_specific_from_token(&token).as_deref(),
        Some(id_token.as_str())
    );
    assert_eq!(
        provider.email_from_token(&token).as_deref(),
        Some("octocat@github.com")
    );
}

#[test]
fn test_safe_user_code_derivation() {
    let link = "0123456789abcdef0123456789abcdef";
    let user_code: String = link.chars().take(8).collect::<String>().to_uppercase();
    assert_eq!(user_code, "01234567");
}

#[test]
fn test_parse_poll_json_ok() {
    let json_raw = r#"{
        "status": "ok",
        "token": "tok_12345",
        "login": "dev_user",
        "avatar": "https://avatar.url",
        "ackRequired": true
    }"#;

    let json: serde_json::Value = serde_json::from_str(json_raw).unwrap();
    assert_eq!(json.get("status").and_then(|v| v.as_str()), Some("ok"));
    assert_eq!(
        json.get("token").and_then(|v| v.as_str()),
        Some("tok_12345")
    );
    assert_eq!(json.get("login").and_then(|v| v.as_str()), Some("dev_user"));
}

#[tokio::test]
async fn post_exchange_decrypts_oauth_provider_specific_and_sets_label() {
    let pool = Arc::new(
        openproxy_db::DbPool::test_pool_with_prefix("openproxy-eac-post-exchange")
            .expect("open test pool"),
    );
    let master_key = MasterKey::generate().expect("generate master key");
    let upstream = Arc::new(UpstreamClient::new());

    let meta_json = serde_json::to_string(&EacAccountMeta {
        login: "octocat".into(),
        avatar: "https://github.com/images/octocat.png".into(),
        auth_provider: "github".into(),
    })
    .expect("serialize meta");
    let encrypted_meta =
        openproxy_db::accounts::encrypt_oauth_provider_specific(&meta_json, &master_key)
            .expect("encrypt oauth_provider_specific");

    let account_id = {
        let w = pool.writer();
        w.execute(
            "INSERT INTO providers(id, name, base_url, auth_type, format) VALUES ('eac', 'EAC', 'https://example.com', 'oauth', 'openai')",
            [],
        )
        .expect("seed eac provider");
        w.execute(
            "INSERT INTO accounts(provider_id, auth_type, label, oauth_provider_specific) VALUES ('eac', 'oauth', '', ?1)",
            rusqlite::params![encrypted_meta],
        )
        .expect("seed eac account");
        AccountId(w.last_insert_rowid())
    };

    let provider = EacOAuthProvider::new();
    provider
        .post_exchange(account_id, &pool, &master_key, &upstream)
        .await
        .expect("post_exchange must succeed");

    let label: Option<String> = {
        let r = pool.reader();
        r.query_row(
            "SELECT label FROM accounts WHERE id = ?1",
            rusqlite::params![account_id.0],
            |row| row.get(0),
        )
        .expect("read account label")
    };
    assert_eq!(label.as_deref(), Some("EAC (octocat)"));
}
