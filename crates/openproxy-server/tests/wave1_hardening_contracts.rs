//! Dedicated Wave 3 regression contracts for Wave 1 hardening in `openproxy-server`.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use axum::http::{HeaderMap, HeaderValue};
use openproxy_server::client_ip::resolve_client_ip;

#[test]
fn resolve_client_ip_handles_multiple_xff_headers_in_order() {
    let mut headers = HeaderMap::new();
    headers.append("x-forwarded-for", HeaderValue::from_static("198.51.100.10"));
    headers.append(
        "x-forwarded-for",
        HeaderValue::from_static("203.0.113.50, 10.0.0.2"),
    );
    let peer = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)), 443);
    let trusted = vec!["10.0.0.0/8".to_string()];

    // Rightmost untrusted across combined headers must be 203.0.113.50.
    let resolved = resolve_client_ip(&headers, Some(&peer), &trusted);
    assert_eq!(resolved, Some(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 50))));
}

#[test]
fn resolve_client_ip_handles_multiple_forwarded_headers_and_case_insensitive_for() {
    let mut headers = HeaderMap::new();
    headers.append(
        "forwarded",
        HeaderValue::from_static("proto=https; FOR=198.51.100.77"),
    );
    headers.append("forwarded", HeaderValue::from_static("For=10.0.0.3"));
    let peer = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)), 443);
    let trusted = vec!["10.0.0.0/8".to_string()];

    let resolved = resolve_client_ip(&headers, Some(&peer), &trusted);
    assert_eq!(resolved, Some(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 77))));
}
