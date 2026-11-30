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
