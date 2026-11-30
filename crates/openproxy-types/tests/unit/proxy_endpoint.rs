use super::valid_auth;

#[test]
fn proxy_credentials_are_bounded_in_bytes() {
    let max_socks = format!("{}a", "é".repeat(127));
    let oversized_socks = "é".repeat(128);
    assert!(valid_auth("socks4", Some(&max_socks), None));
    assert!(!valid_auth("socks4", Some(&oversized_socks), None));
    assert!(valid_auth("socks5", Some("u"), Some(&max_socks)));
    assert!(!valid_auth("socks5", Some("u"), Some(&oversized_socks)));

    let max_basic = "é".repeat(2047);
    let oversized_basic = "é".repeat(2048);
    for scheme in ["http", "https"] {
        assert!(valid_auth(scheme, Some("u"), Some(&max_basic)));
        assert!(!valid_auth(scheme, Some("u"), Some(&oversized_basic)));
    }
}
