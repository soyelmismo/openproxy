use super::*;

#[test]
fn test_extract_query_param() {
    let q =
        "redirect=zcode%3A%2F%2Foauth%2Fcallback&app_version=3.14.0&code=code-123&state=state-456";
    assert_eq!(extract_query_param(q, "code").as_deref(), Some("code-123"));
    assert_eq!(
        extract_query_param(q, "state").as_deref(),
        Some("state-456")
    );
    assert_eq!(extract_query_param(q, "notfound"), None);
}

#[test]
fn test_parse_oauth_callback_input_formats() {
    // raw code
    let (c1, s1) = parse_oauth_callback_input("code-raw-123");
    assert_eq!(c1, "code-raw-123");
    assert_eq!(s1, None);

    // hash fragment
    let (c2, s2) = parse_oauth_callback_input("code-frag#state-frag");
    assert_eq!(c2, "code-frag");
    assert_eq!(s2.as_deref(), Some("state-frag"));

    // full HTTP callback URL
    let (c3, s3) = parse_oauth_callback_input(
        "https://zcode.z.ai/app/oauth/login?redirect=zcode%3A%2F%2Foauth%2Fcallback&code=code-xyz&state=state-abc",
    );
    assert_eq!(c3, "code-xyz");
    assert_eq!(s3.as_deref(), Some("state-abc"));

    // custom desktop protocol URI
    let (c4, s4) =
        parse_oauth_callback_input("zcode://oauth/callback?code=code-proto&state=state-proto");
    assert_eq!(c4, "code-proto");
    assert_eq!(s4.as_deref(), Some("state-proto"));

    // alternate apiKey param
    let (c5, s5) = parse_oauth_callback_input("https://example.com/callback?apiKey=key-999");
    assert_eq!(c5, "key-999");
    assert_eq!(s5, None);
}

#[test]
fn test_resolver_default_and_custom() {
    let resolver =
        OAuthEndpointResolver::new("NONEXISTENT_OAUTH_ENV_VAR", "https://api.example.com");
    assert_eq!(resolver.base_url(), "https://api.example.com");
    assert_eq!(
        resolver.url_with_path("/v1/token"),
        "https://api.example.com/v1/token"
    );
    assert!(!resolver.has_custom_base());

    let custom = resolver.with_custom_base("http://127.0.0.1:9000/");
    assert!(custom.has_custom_base());
    assert_eq!(custom.base_url(), "http://127.0.0.1:9000/");
    assert_eq!(
        custom.url_with_path("v1/token"),
        "http://127.0.0.1:9000/v1/token"
    );
}

#[test]
fn test_check_oauth_status_ok_and_err() {
    assert!(check_oauth_status(http::StatusCode::OK, "test", b"ok").is_ok());
    let err = check_oauth_status(http::StatusCode::BAD_REQUEST, "test", b"fail").unwrap_err();
    assert!(err.to_string().contains("400"));
}

#[test]
fn test_parse_expires_in() {
    assert_eq!(parse_expires_in(Some(3600), None), Some(3600));
    assert_eq!(
        parse_expires_in(Some(1800), Some("2099-01-01T00:00:00Z")),
        Some(1800)
    );

    let future_ts = (chrono::Utc::now() + chrono::Duration::seconds(3600)).to_rfc3339();
    let exp = parse_expires_in(None, Some(&future_ts)).expect("future expires_at");
    assert!((3590..=3600).contains(&exp));

    let past_ts = (chrono::Utc::now() - chrono::Duration::seconds(60)).to_rfc3339();
    assert_eq!(parse_expires_in(None, Some(&past_ts)), Some(0));

    assert_eq!(parse_expires_in(None, Some("invalid timestamp")), None);
    assert_eq!(parse_expires_in(None, None), None);
}
