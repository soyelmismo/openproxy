use super::*;
use std::net::{Ipv4Addr, Ipv6Addr};

#[test]
fn test_is_ip_in_cidr() {
    let ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50));
    assert!(is_ip_in_cidr(ip, "192.168.1.0/24"));
    assert!(is_ip_in_cidr(ip, "192.168.0.0/16"));
    assert!(is_ip_in_cidr(ip, "192.168.1.50"));
    assert!(!is_ip_in_cidr(ip, "192.168.2.0/24"));
    assert!(!is_ip_in_cidr(ip, "10.0.0.0/8"));

    let ipv6 = IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1));
    assert!(is_ip_in_cidr(ipv6, "2001:db8::/32"));
    assert!(is_ip_in_cidr(ipv6, "2001:db8::1"));
    assert!(!is_ip_in_cidr(ipv6, "2001:db9::/32"));
}

#[test]
fn test_is_ip_in_cidr_edge_cases() {
    let ip4 = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50));
    let ip6 = IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1));

    // Prefix length 0 matches all addresses of the same family
    assert!(is_ip_in_cidr(ip4, "0.0.0.0/0"));
    assert!(is_ip_in_cidr(ip6, "::/0"));

    // Invalid prefix length range (>32 for IPv4, >128 for IPv6)
    assert!(!is_ip_in_cidr(ip4, "192.168.1.0/33"));
    assert!(!is_ip_in_cidr(ip6, "2001:db8::/129"));

    // Non-numeric prefix length
    assert!(!is_ip_in_cidr(ip4, "192.168.1.0/abc"));

    // IP version mismatch
    assert!(!is_ip_in_cidr(ip4, "2001:db8::/32"));
    assert!(!is_ip_in_cidr(ip6, "192.168.1.0/24"));
}

#[test]
fn test_is_trusted_proxy_loopback() {
    let local_v4 = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let local_v4_alias = IpAddr::V4(Ipv4Addr::new(127, 0, 0, 253));
    let local_v6 = IpAddr::V6(Ipv6Addr::LOCALHOST);
    let public_ip = IpAddr::V4(Ipv4Addr::new(203, 0, 113, 1));

    // Security: loopback is NOT trusted by default. Operators who want
    // X-Forwarded-For / X-Real-IP honored must explicitly list the
    // proxy's IP in `server.trusted_proxies`.
    let empty_trusted: Vec<String> = Vec::new();
    assert!(!is_trusted_proxy(local_v4, &empty_trusted));
    assert!(!is_trusted_proxy(local_v4_alias, &empty_trusted));
    assert!(!is_trusted_proxy(local_v6, &empty_trusted));
    assert!(!is_trusted_proxy(public_ip, &empty_trusted));

    // Explicit opt-in: list loopback (or any CIDR) and it is trusted.
    let loopback_trusted = vec!["127.0.0.0/8".to_string(), "::1".to_string()];
    assert!(is_trusted_proxy(local_v4, &loopback_trusted));
    assert!(is_trusted_proxy(local_v4_alias, &loopback_trusted));
    assert!(is_trusted_proxy(local_v6, &loopback_trusted));
    assert!(!is_trusted_proxy(public_ip, &loopback_trusted));

    let custom_trusted = vec!["203.0.113.0/24".to_string()];
    assert!(is_trusted_proxy(public_ip, &custom_trusted));
}

#[test]
fn test_parse_ip_or_bracketed() {
    assert_eq!(
        parse_ip_or_bracketed("192.0.2.1"),
        Some(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)))
    );
    assert_eq!(
        parse_ip_or_bracketed("192.0.2.1:8080"),
        Some(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)))
    );
    assert_eq!(
        parse_ip_or_bracketed("\"192.0.2.1\""),
        Some(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)))
    );
    assert_eq!(
        parse_ip_or_bracketed("[2001:db8::1]"),
        Some(IpAddr::V6("2001:db8::1".parse().unwrap()))
    );
    assert_eq!(
        parse_ip_or_bracketed("[2001:db8::1]:443"),
        Some(IpAddr::V6("2001:db8::1".parse().unwrap()))
    );
    assert_eq!(parse_ip_or_bracketed("invalid"), None);
    assert_eq!(parse_ip_or_bracketed(""), None);
}

#[test]
fn test_resolve_client_ip_behind_nginx() {
    let mut headers = HeaderMap::new();
    headers.insert("x-real-ip", "198.51.100.42".parse().unwrap());
    headers.insert(
        "x-forwarded-for",
        "198.51.100.42, 127.0.0.1".parse().unwrap(),
    );

    let peer = "127.0.0.253:8787".parse::<SocketAddr>().unwrap();
    // Security: nginx-on-loopback deployment requires explicit opt-in.
    let trusted = vec!["127.0.0.0/8".to_string()];

    let resolved = resolve_client_ip(&headers, Some(&peer), &trusted);
    assert_eq!(resolved, Some(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 42))));
}

#[test]
fn test_resolve_client_ip_anti_spoofing() {
    // Direct request from untrusted IP pretending to be another IP
    let mut headers = HeaderMap::new();
    headers.insert("x-real-ip", "1.1.1.1".parse().unwrap());
    headers.insert("x-forwarded-for", "1.1.1.1".parse().unwrap());

    let untrusted_peer = "203.0.113.50:12345".parse::<SocketAddr>().unwrap();
    let trusted: Vec<String> = Vec::new();

    let resolved = resolve_client_ip(&headers, Some(&untrusted_peer), &trusted);
    // Must ignore spoofed headers and return the untrusted peer's actual IP
    assert_eq!(resolved, Some(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 50))));
}

/// OP-08: a client behind a trusted proxy spoofs a leftmost XFF entry
/// (`X-Forwarded-For: 1.2.3.4`); the proxy appends the real client IP.
/// The rightmost-untrusted entry must win — the leftmost is dead simple
/// for the client to forge.
#[test]
fn test_resolve_client_ip_xff_spoofed_leftmost_ignored() {
    let mut headers = HeaderMap::new();
    headers.insert("x-forwarded-for", "1.2.3.4, 198.51.100.42".parse().unwrap());
    let peer = "127.0.0.1:8787".parse::<SocketAddr>().unwrap();
    // Explicit opt-in: 127.0.0.0/8 is trusted.
    let trusted = vec!["127.0.0.0/8".to_string()];

    let resolved = resolve_client_ip(&headers, Some(&peer), &trusted);
    assert_eq!(resolved, Some(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 42))));
}

/// OP-08: multi-hop chain — trusted proxies are skipped from the right
/// until the first untrusted address.
#[test]
fn test_resolve_client_ip_xff_multihop_skips_trusted() {
    let mut headers = HeaderMap::new();
    headers.insert(
        "x-forwarded-for",
        "1.2.3.4, 198.51.100.42, 10.0.0.7".parse().unwrap(),
    );
    let peer = "10.0.0.9:8787".parse::<SocketAddr>().unwrap();
    let trusted = vec!["10.0.0.0/8".to_string()];

    let resolved = resolve_client_ip(&headers, Some(&peer), &trusted);
    assert_eq!(resolved, Some(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 42))));
}

/// OP-08: every XFF entry is a trusted proxy → fall back to the peer.
#[test]
fn test_resolve_client_ip_xff_all_trusted_falls_back_to_peer() {
    let mut headers = HeaderMap::new();
    headers.insert("x-forwarded-for", "127.0.0.2, 127.0.0.3".parse().unwrap());
    let peer = "127.0.0.1:8787".parse::<SocketAddr>().unwrap();
    let trusted = vec!["127.0.0.0/8".to_string()];

    let resolved = resolve_client_ip(&headers, Some(&peer), &trusted);
    assert_eq!(resolved, Some(IpAddr::V4(Ipv4Addr::LOCALHOST)));
}

/// OP-08: RFC 7239 Forwarded uses the rightmost for= entry as well.
#[test]
fn test_resolve_client_ip_forwarded_rightmost() {
    let mut headers = HeaderMap::new();
    headers.insert(
        "forwarded",
        "for=1.2.3.4, for=198.51.100.99".parse().unwrap(),
    );
    let peer = "127.0.0.1:8787".parse::<SocketAddr>().unwrap();
    let trusted = vec!["127.0.0.0/8".to_string()];

    let resolved = resolve_client_ip(&headers, Some(&peer), &trusted);
    assert_eq!(resolved, Some(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 99))));
}

/// Audit H-4: a client behind a trusted proxy spoofs `X-Real-IP` while
/// the proxy (nginx WITHOUT `proxy_set_header X-Real-IP …`) appends the
/// real client IP to `X-Forwarded-For`. The proxy-appended chain must
/// win: `X-Real-IP` is only a fallback for deployments with no chain.
#[test]
fn test_resolve_client_ip_spoofed_x_real_ip_loses_to_xff() {
    let mut headers = HeaderMap::new();
    headers.insert("x-real-ip", "9.9.9.9".parse().unwrap());
    headers.insert("x-forwarded-for", "9.9.9.9, 198.51.100.42".parse().unwrap());
    let peer = "127.0.0.1:8787".parse::<SocketAddr>().unwrap();
    let trusted = vec!["127.0.0.0/8".to_string()];

    let resolved = resolve_client_ip(&headers, Some(&peer), &trusted);
    assert_eq!(
        resolved,
        Some(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 42))),
        "the proxy-appended XFF entry must override a spoofable X-Real-IP"
    );
}

/// Audit H-4: X-Real-IP remains the fallback when no XFF/Forwarded
/// chain exists (proxies configured to only set X-Real-IP).
#[test]
fn test_resolve_client_ip_x_real_ip_fallback_without_chain() {
    let mut headers = HeaderMap::new();
    headers.insert("x-real-ip", "198.51.100.7".parse().unwrap());
    let peer = "127.0.0.1:8787".parse::<SocketAddr>().unwrap();
    let trusted = vec!["127.0.0.0/8".to_string()];

    let resolved = resolve_client_ip(&headers, Some(&peer), &trusted);
    assert_eq!(resolved, Some(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 7))));
}
