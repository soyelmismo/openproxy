//! Dedicated Wave 3 regression contracts for Wave 1 hardening in `openproxy-pipeline`.

use openproxy_pipeline::redact::is_sensitive;

#[test]
fn redact_is_sensitive_covers_apikey_without_separator() {
    assert!(is_sensitive("apikey"));
    assert!(is_sensitive("APIKEY"));
    assert!(is_sensitive("x-api-key"));
    assert!(is_sensitive("authorization"));
    assert!(!is_sensitive("content-type"));
}
