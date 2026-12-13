use super::*;

#[test]
fn test_matrix_signing_format() {
    let (full_url, path_with_query) = build_gateway_url(
        MiniMaxRegion::Global,
        "/api/v1/test",
        "12345",
        1700000000000,
    );
    assert!(full_url.starts_with("https://agent.minimax.io/api/v1/test?"));
    assert!(full_url.contains("user_id=12345"));
    assert!(full_url.contains("client=mcode"));

    let mut req = UpstreamRequest::get(&full_url);
    apply_matrix_headers(
        &mut req,
        &path_with_query,
        None,
        "test-token",
        1700000000000,
    );

    assert!(req.headers.contains_key("x-timestamp"));
    assert!(req.headers.contains_key("x-signature"));
    assert!(req.headers.contains_key("yy"));
    assert_eq!(
        req.headers
            .get("authorization")
            .and_then(|v| v.to_str().ok()),
        Some("Bearer test-token")
    );
}

#[test]
fn test_china_gateway_origin_and_public_gateway_url_params() {
    assert_eq!(
        MiniMaxRegion::China.gateway_origin(),
        "https://agent.minimaxi.com"
    );
    assert_eq!(
        MiniMaxRegion::China.platform_origin(),
        "https://www.minimaxi.com"
    );
    let (full_url, path_with_query) = build_public_gateway_url_with_origin(
        MiniMaxRegion::China.gateway_origin(),
        "/minimax-cloud/api/v1/signin/status",
        "987654",
        MiniMaxRegion::China,
        1_700_000_000_000,
    );
    assert!(full_url.starts_with("https://agent.minimaxi.com/minimax-cloud/api/v1/signin/status?"));
    assert_eq!(
        path_with_query,
        "/minimax-cloud/api/v1/signin/status?device_platform=web&biz_id=3&app_id=3001&version_code=22201&is_desktop=1&desktop_version=0.8.5&unix=1700000000000&timezone_offset=0&sys_language=zh&lang=zh&device_id=0&os_name=linux&browser_name=mcode&user_id=987654&client=mcode"
    );
}
