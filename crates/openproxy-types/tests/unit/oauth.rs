use super::*;

#[test]
fn test_token_response_serde_snake_and_camel() {
    let json_snake = r#"{
        "access_token": "at_123",
        "token_type": "Bearer",
        "expires_in": 3600,
        "refresh_token": "rt_456",
        "scope": "read write",
        "id_token": "id_789"
    }"#;
    let resp: TokenResponse = serde_json::from_str(json_snake).unwrap();
    assert_eq!(resp.access_token, "at_123");
    assert_eq!(resp.token_type, "Bearer");
    assert_eq!(resp.expires_in, Some(3600));
    assert_eq!(resp.refresh_token.as_deref(), Some("rt_456"));
    assert_eq!(resp.scope.as_deref(), Some("read write"));
    assert_eq!(resp.id_token.as_deref(), Some("id_789"));

    let json_camel = r#"{
        "accessToken": "at_123",
        "tokenType": "Bearer",
        "expiresIn": 3600,
        "refreshToken": "rt_456",
        "idToken": "id_789"
    }"#;
    let resp2: TokenResponse = serde_json::from_str(json_camel).unwrap();
    assert_eq!(resp2.access_token, "at_123");
    assert_eq!(resp2.token_type, "Bearer");
}

#[test]
fn test_device_auth_response_serde() {
    let json = r#"{
        "device_code": "dc_1",
        "user_code": "uc_1",
        "verification_uri": "https://auth.example.com/device",
        "verification_uri_complete": "https://auth.example.com/device?user_code=uc_1",
        "expires_in": 1800,
        "interval": 5
    }"#;
    let resp: DeviceAuthorizationResponse = serde_json::from_str(json).unwrap();
    assert_eq!(resp.device_code, "dc_1");
    assert_eq!(resp.user_code, "uc_1");
    assert_eq!(resp.verification_uri, "https://auth.example.com/device");
    assert_eq!(
        resp.verification_uri_complete.as_deref(),
        Some("https://auth.example.com/device?user_code=uc_1")
    );
    assert_eq!(resp.expires_in, Some(1800));
    assert_eq!(resp.interval, Some(5));
}

#[test]
fn test_oauth_debug_redacts_secrets() {
    let tok = TokenResponse {
        access_token: "at_secret_123".to_string(),
        token_type: "Bearer".to_string(),
        expires_in: Some(3600),
        refresh_token: Some("rt_secret_456".to_string()),
        scope: Some("read".to_string()),
        id_token: Some("id_secret_789".to_string()),
    };
    let tok_dbg = format!("{tok:?}");
    assert!(tok_dbg.contains("TokenResponse"));
    assert!(!tok_dbg.contains("at_secret_123"));
    assert!(!tok_dbg.contains("rt_secret_456"));
    assert!(!tok_dbg.contains("id_secret_789"));
    assert!(tok_dbg.contains("[REDACTED]"));

    let dev = DeviceAuthorizationResponse {
        device_code: "dc_secret_xyz".to_string(),
        user_code: "ABCD-EFGH".to_string(),
        verification_uri: "https://auth.example.com/device".to_string(),
        verification_uri_complete: Some(
            "https://auth.example.com/device?user_code=SECRET_COMPLETE".to_string(),
        ),
        expires_in: Some(1800),
        interval: Some(5),
    };
    let dev_dbg = format!("{dev:?}");
    assert!(dev_dbg.contains("DeviceAuthorizationResponse"));
    assert!(!dev_dbg.contains("dc_secret_xyz"));
    assert!(!dev_dbg.contains("SECRET_COMPLETE"));
    assert!(dev_dbg.contains("[REDACTED]"));
}
