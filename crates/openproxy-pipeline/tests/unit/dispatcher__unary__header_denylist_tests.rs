use super::*;

/// Security (audit H-6): framing / hop-by-hop headers configured as
/// provider `extra_headers` must never reach the upstream request.
#[test]
fn populate_upstream_headers_drops_hop_by_hop_and_framing() {
    let mut req = UpstreamRequest::post_json("http://upstream.test/", bytes::Bytes::new());
    populate_upstream_headers(
        &mut req,
        &[
            ("content-length".to_string(), "0".to_string()),
            ("transfer-encoding".to_string(), "chunked".to_string()),
            ("connection".to_string(), "close".to_string()),
            ("host".to_string(), "evil.cdn.example".to_string()),
            ("keep-alive".to_string(), "timeout=1".to_string()),
            ("te".to_string(), "trailers".to_string()),
            ("upgrade".to_string(), "websocket".to_string()),
            // Case-insensitive rejection.
            ("Content-Length".to_string(), "999".to_string()),
            // Legitimate custom headers still pass through.
            ("x-custom-header".to_string(), "value".to_string()),
            ("authorization".to_string(), "Bearer tok".to_string()),
        ],
    );
    assert!(req.headers.get("content-length").is_none());
    assert!(req.headers.get("transfer-encoding").is_none());
    assert!(req.headers.get("connection").is_none());
    assert!(req.headers.get("host").is_none());
    assert!(req.headers.get("keep-alive").is_none());
    assert!(req.headers.get("te").is_none());
    assert!(req.headers.get("upgrade").is_none());
    assert_eq!(
        req.headers
            .get("x-custom-header")
            .and_then(|v| v.to_str().ok()),
        Some("value")
    );
    assert_eq!(
        req.headers
            .get("authorization")
            .and_then(|v| v.to_str().ok()),
        Some("Bearer tok")
    );
}
