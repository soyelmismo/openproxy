//! Dedicated Wave 3 regression contracts for Wave 1 hardening in `openproxy-types`.

use openproxy_types::config::CreditsConfig;
use openproxy_types::proxy_endpoint::canonical_host;
use openproxy_types::quota::parse_reset_time;
use openproxy_types::redaction::redact_secrets;

#[test]
fn redact_secrets_strips_url_userinfo_query_secrets_and_json_headers() {
    let url_userinfo = redact_secrets(
        "failed connecting to https://alice:supersecretpass@proxy.example.com:8443/v1",
    );
    assert!(
        !url_userinfo.contains("supersecretpass"),
        "leaked userinfo: {url_userinfo}"
    );

    let query_secret = redact_secrets(
        "GET https://api.example.com/v1/models?api_key=sk-live-99999&token=tok_abc123&ok=1",
    );
    assert!(
        !query_secret.contains("sk-live-99999"),
        "leaked api_key query: {query_secret}"
    );
    assert!(
        !query_secret.contains("tok_abc123"),
        "leaked token query: {query_secret}"
    );

    let json_hdr = redact_secrets(r#"{"x-api-key": "secret-header-val-12345", "ok": true}"#);
    assert!(
        !json_hdr.contains("secret-header-val-12345"),
        "leaked json header: {json_hdr}"
    );
}

#[test]
fn parse_reset_time_rejects_non_finite_and_negative_durations() {
    assert_eq!(parse_reset_time("NaN"), None);
    assert_eq!(parse_reset_time("inf"), None);
    assert_eq!(parse_reset_time("-inf"), None);
    assert_eq!(parse_reset_time("-10"), None);
    assert_eq!(parse_reset_time("-5s"), None);
    assert!(parse_reset_time("60").is_some());
    assert!(parse_reset_time("1m30s").is_some());
}

#[test]
fn canonical_host_strips_trailing_fqdn_dot() {
    assert_eq!(
        canonical_host("example.com.").as_deref(),
        Some("example.com")
    );
    assert_eq!(
        canonical_host("API.Example.COM.").as_deref(),
        Some("api.example.com")
    );
    assert_eq!(canonical_host(".").as_deref(), None);
}

#[test]
fn credits_config_requires_0x_prefix_and_rejects_zero_evm_address() {
    let valid_addr = "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913";
    let make = |collector: &str| -> CreditsConfig {
        let json = serde_json::json!({
            "rpc_url": "https://mainnet.base.org",
            "usdc_address": valid_addr,
            "collector_address": collector,
        });
        match serde_json::from_value(json) {
            Ok(cfg) => cfg,
            Err(e) => panic!("failed to deserialize CreditsConfig: {e}"),
        }
    };

    assert!(make(valid_addr).validate().is_ok());
    let mut cfg = make(valid_addr);
    assert!(cfg.ignored_transfer_senders.is_empty());
    cfg.ignored_transfer_senders = vec!["0X0F7A3A8F4DA01637D1202BB5443FCF7F88F99FD2".into()];
    assert!(cfg.validate().is_ok());
    cfg.ignored_transfer_senders.push("0xnot-an-address".into());
    assert!(matches!(cfg.validate(), Err(e) if e.contains("ignored_transfer_senders[1]")));
    assert!(
        make("833589fCD6eDb6E08f4c7C32D4f71b54bdA02913")
            .validate()
            .is_err()
    );
    assert!(
        make("0x0000000000000000000000000000000000000000")
            .validate()
            .is_err()
    );
}
