use crate::free_proxies::scrapers::{
    MAX_FEED_BYTES, MAX_PROXIES_PER_SOURCE, parse_custom_proxy_line,
};
use httpmock::prelude::*;

#[tokio::test]
async fn json_scraper_rejects_oversized_feed() {
    let server = MockServer::start();
    let oversized = "x".repeat(MAX_FEED_BYTES + 1);
    server.mock(|when, then| {
        when.method(GET).path("/big.json");
        then.status(200).body(oversized);
    });

    let url = format!("{}/big.json", server.base_url());
    let err = crate::free_proxies::scrapers::sync_vakhov(&url)
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("feed exceeds"),
        "expected bounded feed error, got: {err}"
    );
}

#[tokio::test]
async fn geonode_scraper_rejects_oversized_feed() {
    let server = MockServer::start();
    let oversized = "x".repeat(MAX_FEED_BYTES + 1);
    server.mock(|when, then| {
        when.method(GET).path("/geonode");
        then.status(200).body(oversized);
    });

    let url = format!("{}/geonode", server.base_url());
    let err = crate::free_proxies::scrapers::sync_geonode(&url)
        .await
        .unwrap_err();
    assert!(
        err.to_string().contains("feed exceeds"),
        "expected bounded feed error, got: {err}"
    );
}

#[test]
fn custom_proxy_line_parsing_respects_source_cap() {
    let lines = (0..(MAX_PROXIES_PER_SOURCE + 5))
        .map(|i| {
            let b3 = (i / 250) % 250;
            let b4 = (i % 250) + 1;
            format!("198.51.{b3}.{b4}:8080")
        })
        .collect::<Vec<_>>()
        .join("\n");
    let count = lines
        .lines()
        .filter_map(|l| parse_custom_proxy_line(l, "cap_test", 0))
        .take(MAX_PROXIES_PER_SOURCE)
        .count();
    assert_eq!(count, MAX_PROXIES_PER_SOURCE);
}

#[tokio::test]
async fn fetch_bounded_bytes_enforces_exact_boundary_headers_and_status() {
    let server = MockServer::start();

    let exact_body = vec![b'a'; MAX_FEED_BYTES];
    let exact_mock = server.mock(|when, then| {
        when.method(GET)
            .path("/exact")
            .header("accept", "application/json")
            .header("user-agent", "OpenProxyTest/1.0");
        then.status(200).body(exact_body.clone());
    });

    server.mock(|when, then| {
        when.method(GET).path("/overflow");
        then.status(200).body(vec![b'b'; MAX_FEED_BYTES + 1]);
    });

    server.mock(|when, then| {
        when.method(GET).path("/err502");
        then.status(502).body("bad gateway");
    });

    let headers = [
        (
            http::header::ACCEPT,
            http::HeaderValue::from_static("application/json"),
        ),
        (
            http::header::USER_AGENT,
            http::HeaderValue::from_static("OpenProxyTest/1.0"),
        ),
    ];

    // Exact boundary (MAX_FEED_BYTES) succeeds and forwards extra_headers.
    let client = openproxy_adapters::upstream::UpstreamClient::new();
    let bytes = crate::free_proxies::scrapers::fetch_bounded_bytes(
        &client,
        &format!("{}/exact", server.base_url()),
        "BoundaryTest",
        &headers,
    )
    .await
    .expect("exact MAX_FEED_BYTES must succeed");
    assert_eq!(bytes.len(), MAX_FEED_BYTES);
    exact_mock.assert();

    // MAX_FEED_BYTES + 1 is rejected with "feed exceeds".
    let err_over = crate::free_proxies::scrapers::fetch_bounded_bytes(
        &client,
        &format!("{}/overflow", server.base_url()),
        "BoundaryTest",
        &[],
    )
    .await
    .unwrap_err();
    assert!(
        err_over.to_string().contains("feed exceeds"),
        "expected feed exceeds error, got: {err_over}"
    );

    // Non-200 status is rejected with "{label} HTTP status: 502 ...".
    let err_status = crate::free_proxies::scrapers::fetch_bounded_bytes(
        &client,
        &format!("{}/err502", server.base_url()),
        "BoundaryTest",
        &[],
    )
    .await
    .unwrap_err();
    assert!(
        err_status
            .to_string()
            .contains("BoundaryTest HTTP status: 502"),
        "expected formatted status error, got: {err_status}"
    );
}

#[test]
fn net_added_count_clamps_negative_delta_to_zero() {
    assert_eq!(super::net_added_count(100, 40), 0);
    assert_eq!(super::net_added_count(1, 0), 0);
    assert_eq!(super::net_added_count(i64::MAX, 0), 0);
    assert_eq!(super::net_added_count(5, -10), 0);
    assert_eq!(super::net_added_count(50, 50), 0);
    assert_eq!(super::net_added_count(10, 27), 17);
}
