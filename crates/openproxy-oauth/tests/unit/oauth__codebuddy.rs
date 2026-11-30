use super::*;

#[test]
fn apply_codebuddy_no_auth_headers_sets_all_four_flags() {
    let mut req = UpstreamRequest::get_json("https://www.workbuddy.ai/v2/plugin/auth/token");
    apply_codebuddy_no_auth_headers(&mut req);

    for name in [
        "x-no-authorization",
        "x-no-user-id",
        "x-no-enterprise-id",
        "x-no-department-info",
    ] {
        assert_eq!(
            req.headers.get(name).and_then(|v| v.to_str().ok()),
            Some("true"),
            "header {name} must be set to 'true'"
        );
    }
}

#[test]
fn parse_codebuddy_token_response_handles_camel_snake_fallback_and_ttl_clamp() {
    // camelCase with huge expiresIn must clamp to CODEBUDDY_MAX_EXPIRES_IN_SECS
    let camel = serde_json::json!({
        "refreshToken": "rt-camel",
        "expiresIn": 31_536_000u64,
        "tokenType": "CustomBearer",
        "idToken": "id-camel"
    });
    let tok_camel = parse_codebuddy_token_response(&camel, "at-camel", Some("rt-fallback"));
    assert_eq!(tok_camel.access_token, "at-camel");
    assert_eq!(tok_camel.refresh_token.as_deref(), Some("rt-camel"));
    assert_eq!(tok_camel.expires_in, Some(CODEBUDDY_MAX_EXPIRES_IN_SECS));
    assert_eq!(tok_camel.token_type, "CustomBearer");
    assert_eq!(tok_camel.id_token.as_deref(), Some("id-camel"));

    // snake_case omitting refresh_token/token_type/expires_in uses fallback + defaults
    let snake = serde_json::json!({
        "expires_in": 1800u64,
        "id_token": "id-snake"
    });
    let tok_snake = parse_codebuddy_token_response(&snake, "at-snake", Some("rt-fallback"));
    assert_eq!(tok_snake.access_token, "at-snake");
    assert_eq!(tok_snake.refresh_token.as_deref(), Some("rt-fallback"));
    assert_eq!(tok_snake.expires_in, Some(1800));
    assert_eq!(tok_snake.token_type, "Bearer");
    assert_eq!(tok_snake.id_token.as_deref(), Some("id-snake"));

    // missing both expires_in and expires_at defaults to CODEBUDDY_MAX_EXPIRES_IN_SECS
    let minimal = serde_json::json!({});
    let tok_min = parse_codebuddy_token_response(&minimal, "at-min", None);
    assert_eq!(tok_min.refresh_token, None);
    assert_eq!(tok_min.expires_in, Some(CODEBUDDY_MAX_EXPIRES_IN_SECS));
    assert_eq!(tok_min.token_type, "Bearer");
}
