use super::*;

#[test]
fn extract_domain_rejects_injection_and_malformed_inputs() {
    assert_eq!(
        extract_domain("https://api.openai.com/v1"),
        Some("api.openai.com".to_string())
    );
    assert_eq!(
        extract_domain("http://127.0.0.1:8787/v1"),
        Some("127.0.0.1".to_string())
    );
    assert_eq!(
        extract_domain("http://[::1]:8080/v1"),
        Some("::1".to_string())
    );
    assert_eq!(
        extract_domain("localhost:3000"),
        Some("localhost".to_string())
    );
    // Reject userinfo (@), query/fragment injection in host, non-http(s) schemes, control chars
    assert_eq!(extract_domain("https://public.com@127.0.0.1/v1"), None);
    assert_eq!(extract_domain("https://public.com@evil.com/v1"), None);
    assert_eq!(
        extract_domain("https://evil.com?sz=999"),
        Some("evil.com".to_string())
    );
    assert_eq!(
        extract_domain("https://evil.com#frag"),
        Some("evil.com".to_string())
    );
    assert_eq!(extract_domain("https://evil.com%2Ffoo/v1"), None);
    assert_eq!(extract_domain("https://evil.com\n/v1"), None);
    assert_eq!(extract_domain("javascript://alert(1)"), None);
    assert_eq!(extract_domain("file:///etc/passwd"), None);
    assert_eq!(extract_domain("https://evil.com:notaport/v1"), None);
    assert_eq!(extract_domain(""), None);
}

#[test]
fn is_loopback_or_private_host_blocks_ipv4_compatible_and_reserved_ranges() {
    assert!(is_loopback_or_private_host("::127.0.0.1"));
    assert!(is_loopback_or_private_host("::169.254.169.254"));
    assert!(is_loopback_or_private_host("0.1.2.3"));
    assert!(is_loopback_or_private_host("198.18.0.1"));
    assert!(is_loopback_or_private_host("240.0.0.1"));
    assert!(is_loopback_or_private_host("224.0.0.1"));
    assert!(is_loopback_or_private_host("ff02::1"));
    assert!(!is_loopback_or_private_host("8.8.8.8"));
    assert!(!is_loopback_or_private_host("api.openai.com"));
}
