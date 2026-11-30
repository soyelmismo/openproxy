use super::*;
use http::HeaderValue;

fn hmap(pairs: &[(&'static str, &'static str)]) -> HeaderMap {
    let mut m = HeaderMap::new();
    for (k, v) in pairs {
        m.insert(*k, HeaderValue::from_str(v).unwrap());
    }
    m
}

#[test]
fn authorization_is_redacted_case_insensitively() {
    for raw in ["authorization", "Authorization", "AUTHORIZATION"] {
        let m = hmap(&[(raw, "Bearer sk-secret123")]);
        let out = redact_sensitive_headers(&m);
        assert_eq!(out.get("authorization").unwrap(), "[REDACTED]");
        assert_eq!(out.len(), 1);
    }
}

#[test]
fn x_api_key_is_redacted() {
    let m = hmap(&[("x-api-key", "plaintext-key")]);
    let out = redact_sensitive_headers(&m);
    assert_eq!(out.get("x-api-key").unwrap(), "[REDACTED]");
}

#[test]
fn cookie_and_set_cookie_are_redacted() {
    let m = hmap(&[
        ("cookie", "session=abc123"),
        ("set-cookie", "session=abc123; HttpOnly"),
    ]);
    let out = redact_sensitive_headers(&m);
    assert_eq!(out.get("cookie").unwrap(), "[REDACTED]");
    assert_eq!(out.get("set-cookie").unwrap(), "[REDACTED]");
}

#[test]
fn proxy_authorization_and_x_auth_token_are_redacted() {
    let m = hmap(&[
        ("proxy-authorization", "Basic dXNlcjpwYXNz"),
        ("x-auth-token", "bearer-thing"),
    ]);
    let out = redact_sensitive_headers(&m);
    assert_eq!(out.get("proxy-authorization").unwrap(), "[REDACTED]");
    assert_eq!(out.get("x-auth-token").unwrap(), "[REDACTED]");
}

#[test]
fn non_sensitive_headers_are_passed_through() {
    let m = hmap(&[
        ("authorization", "Bearer sk-secret123"),
        ("content-type", "application/json"),
        ("user-agent", "openproxy-test/0.1"),
        ("x-request-id", "abc-123"),
    ]);
    let out = redact_sensitive_headers(&m);
    assert_eq!(out.get("authorization").unwrap(), "[REDACTED]");
    assert_eq!(out.get("content-type").unwrap(), "application/json");
    assert_eq!(out.get("user-agent").unwrap(), "openproxy-test/0.1");
    assert_eq!(out.get("x-request-id").unwrap(), "abc-123");
    assert_eq!(out.len(), 4);
}

#[test]
fn non_ascii_values_become_empty_string() {
    let m = hmap(&[("authorization", "Bearer sk-secret")]);
    // Non-ASCII must be injected as raw bytes to bypass HeaderValue::from_str.
    let mut m = m;
    m.insert(
        "x-custom",
        HeaderValue::from_bytes(b"\xff\xfe raw-bytes").unwrap(),
    );
    let out = redact_sensitive_headers(&m);
    assert_eq!(out.get("x-custom").unwrap(), "");
}

#[test]
fn empty_headermap_yields_empty_btreemap() {
    let m = HeaderMap::new();
    let out = redact_sensitive_headers(&m);
    assert!(out.is_empty());
}

#[test]
fn is_sensitive_matches_full_list() {
    let known_sensitive = [
        "authorization",
        "x-api-key",
        "api-key",
        "x-goog-api-key",
        "cookie",
        "set-cookie",
        "proxy-authorization",
        "x-auth-token",
    ];
    for h in known_sensitive {
        assert!(is_sensitive(h), "{h} should be sensitive");
        assert!(is_sensitive(&h.to_uppercase()), "uppercase {h}");
    }
    assert!(!is_sensitive("content-type"));
    assert!(!is_sensitive("user-agent"));
    assert!(!is_sensitive("x-custom"));
}

/// `redact_btreemap_sensitive` must redact mixed-case keys, preserve
/// non-sensitive entries verbatim, and return a NEW BTreeMap of the same length.
#[test]
fn redact_btreemap_sensitive_redacts_known_keys_and_passes_through() {
    let mut input: BTreeMap<String, String> = BTreeMap::new();
    input.insert("authorization".to_string(), "Bearer sk-XYZ".to_string());
    input.insert("Authorization".to_string(), "Bearer sk-MIXED".to_string());
    input.insert("content-type".to_string(), "application/json".to_string());
    input.insert("x-api-key".to_string(), "sk-abc".to_string());
    input.insert("x-request-id".to_string(), "abc-123".to_string());

    let out = redact_btreemap_sensitive(input);
    // All sensitive variants are now [REDACTED].
    assert_eq!(
        out.get("authorization"),
        Some(&REDACTED_PLACEHOLDER.to_string())
    );
    assert_eq!(
        out.get("Authorization"),
        Some(&REDACTED_PLACEHOLDER.to_string())
    );
    assert_eq!(
        out.get("x-api-key"),
        Some(&REDACTED_PLACEHOLDER.to_string())
    );
    // Non-sensitive entries untouched.
    assert_eq!(
        out.get("content-type"),
        Some(&"application/json".to_string())
    );
    assert_eq!(out.get("x-request-id"), Some(&"abc-123".to_string()));
    // Length preserved: values are replaced, keys never removed.
    assert_eq!(out.len(), 5);
}

// Values are capped at REDACTED_HEADER_VALUE_MAX (4 KiB) on both entry points.

#[test]
fn header_value_under_cap_is_preserved() {
    // A normal User-Agent must round-trip untruncated.
    let mut h = HeaderMap::new();
    let ua = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36";
    h.insert("user-agent", HeaderValue::from_str(ua).unwrap());
    let out = redact_sensitive_headers(&h);
    assert_eq!(out.get("user-agent"), Some(&ua.to_string()));
    assert!(!out["user-agent"].ends_with("...[truncated]"));
}

#[test]
fn header_value_over_cap_is_truncated_with_marker() {
    // 64 KiB: 16x the cap, must truncate to the cap plus marker.
    let mut h = HeaderMap::new();
    let huge = "x".repeat(64 * 1024);
    h.insert("user-agent", HeaderValue::from_str(&huge).unwrap());
    let out = redact_sensitive_headers(&h);
    let v = out.get("user-agent").expect("present");
    assert!(
        v.ends_with("...[truncated]"),
        "truncation marker missing, got len={}",
        v.len()
    );
    // Kept prefix stays within the cap (byte 4096 for ASCII 'x').
    let kept = v.strip_suffix("...[truncated]").unwrap();
    assert!(kept.len() <= REDACTED_HEADER_VALUE_MAX);
    assert!(kept.len() >= REDACTED_HEADER_VALUE_MAX - 4);
}

#[test]
fn multi_byte_header_value_truncation() {
    // 1024 emoji = exactly the cap; 1025 pushes it over.
    let huge = "🚀".repeat(1025);

    let mut map = BTreeMap::new();
    map.insert("user-agent".to_string(), huge);
    let out = redact_btreemap_sensitive(map);
    let v = out.get("user-agent").expect("present");
    assert!(v.ends_with("...[truncated]"));
    let kept = v.strip_suffix("...[truncated]").unwrap();
    assert!(kept.len() <= REDACTED_HEADER_VALUE_MAX);
    // Kept prefix must not end in a partial multi-byte char.
    assert!(String::from_utf8(kept.as_bytes().to_vec()).is_ok());
}

#[test]
fn multi_byte_header_key_handled_safely() {
    let mut btree = BTreeMap::new();
    // Multi-byte key: `is_sensitive` must handle it safely.
    btree.insert("🚀-header".to_string(), "value".to_string());
    let out = redact_btreemap_sensitive(btree);
    assert_eq!(out.get("🚀-header").unwrap(), "value");
}

#[test]
fn empty_header_value_is_handled() {
    let mut h = HeaderMap::new();
    h.insert("user-agent", HeaderValue::from_str("").unwrap());
    let out = redact_sensitive_headers(&h);
    assert_eq!(out.get("user-agent"), Some(&String::new()));
}

#[test]
fn header_keys_case_insensitivity() {
    let mut h = HeaderMap::new();
    h.insert(
        "AUTHORIZATION",
        HeaderValue::from_str("Bearer secret").unwrap(),
    );
    let out = redact_sensitive_headers(&h);
    // axum lowercases HeaderMap keys, but exercise the logic anyway.
    assert_eq!(out.get("authorization").unwrap(), "[REDACTED]");

    let mut btree = BTreeMap::new();
    btree.insert("X-API-KEY".to_string(), "secret".to_string());
    let out2 = redact_btreemap_sensitive(btree);
    assert_eq!(out2.get("X-API-KEY").unwrap(), "[REDACTED]");

    let mut btree2 = BTreeMap::new();
    btree2.insert("x-AuTh-ToKeN".to_string(), "secret".to_string());
    let out3 = redact_btreemap_sensitive(btree2);
    assert_eq!(out3.get("x-AuTh-ToKeN").unwrap(), "[REDACTED]");
}

#[test]
fn btreemap_path_also_caps() {
    // The cap must apply to both entry points or they diverge.
    use std::collections::BTreeMap;
    let mut h = BTreeMap::new();
    h.insert("user-agent".to_string(), "x".repeat(64 * 1024));
    let out = redact_btreemap_sensitive(h);
    let v = out.get("user-agent").expect("present");
    assert!(v.ends_with("...[truncated]"));
    let kept = v.strip_suffix("...[truncated]").unwrap();
    assert!(kept.len() <= REDACTED_HEADER_VALUE_MAX);
}

#[test]
fn x_authorization_and_x_auth_sign_are_redacted_case_insensitively() {
    for raw in ["x-authorization", "X-Authorization", "X-AUTHORIZATION"] {
        let m = hmap(&[(raw, "Bearer live-credential")]);
        let out = redact_sensitive_headers(&m);
        assert_eq!(out.get("x-authorization").unwrap(), "[REDACTED]");

        let mut btree = BTreeMap::new();
        btree.insert(raw.to_string(), "Bearer live-credential".to_string());
        let out_bt = redact_btreemap_sensitive(btree);
        assert_eq!(out_bt.get(raw).unwrap(), "[REDACTED]");
    }

    for raw in ["x-auth-sign", "X-Auth-Sign", "X-AUTH-SIGN"] {
        let m = hmap(&[(raw, "hmac-sha256-deadbeef")]);
        let out = redact_sensitive_headers(&m);
        assert_eq!(out.get("x-auth-sign").unwrap(), "[REDACTED]");

        let mut btree = BTreeMap::new();
        btree.insert(raw.to_string(), "hmac-sha256-deadbeef".to_string());
        let out_bt = redact_btreemap_sensitive(btree);
        assert_eq!(out_bt.get(raw).unwrap(), "[REDACTED]");
    }
}
