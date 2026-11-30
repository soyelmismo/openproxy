use super::*;

#[test]
fn test_parse_retry_after_ms() {
    // Empty string
    assert_eq!(parse_retry_after_ms(""), None);
    assert_eq!(parse_retry_after_ms("   "), None);

    // Float / Int seconds
    assert_eq!(parse_retry_after_ms("10"), Some(10000));
    assert_eq!(parse_retry_after_ms("1.5"), Some(1500));
    assert_eq!(parse_retry_after_ms("0"), Some(0));

    // Invalid strings
    assert_eq!(parse_retry_after_ms("abc"), None);
    assert_eq!(parse_retry_after_ms("-1"), None);

    // Date parsing is hard to test deterministically for future without mocking time,
    // but we can test past dates returning 0
    let past_date = "Fri, 31 Dec 1999 23:59:59 GMT";
    assert_eq!(parse_retry_after_ms(past_date), Some(0));

    // test valid future date parsing logic roughly
    let future_date = (chrono::Utc::now() + chrono::Duration::seconds(10)).to_rfc2822();
    let res = parse_retry_after_ms(&future_date).unwrap();
    // Since some time passes between now and parsing, it's roughly 10000
    assert!(res > 8000 && res <= 10000);
}

#[test]
fn test_is_upstream_health_issue() {
    let timeout_err = CoreError::UpstreamTimeout {
        phase: "first_byte".into(),
        ms: 5000,
    };
    assert!(is_upstream_health_issue(&timeout_err));

    let idle_timeout = CoreError::UpstreamTimeout {
        phase: "idle_chunk".into(),
        ms: 5000,
    };
    assert!(!is_upstream_health_issue(&idle_timeout));

    let server_err = CoreError::upstream_error_classified(
        503,
        "opencode-zen",
        "union-alpha",
        "Service Unavailable",
        false,
        openproxy_types::UpstreamErrorClass::Generic,
    );
    assert!(is_upstream_health_issue(&server_err));

    let client_err = CoreError::upstream_error_classified(
        400,
        "opencode-zen",
        "union-alpha",
        "invalid prompt json",
        false,
        openproxy_types::UpstreamErrorClass::Generic,
    );
    assert!(!is_upstream_health_issue(&client_err));

    let masked_err = CoreError::upstream_error_classified(
        400,
        "opencode-zen",
        "union-alpha",
        r#"{"type":"error","error":{"type":"api_error","message":"Error from provider (Console): Upstream request failed: Model is unavailable."}}"#,
        false,
        openproxy_types::UpstreamErrorClass::ResourceExhausted,
    );
    assert!(is_upstream_health_issue(&masked_err));
}

#[test]
fn test_is_model_wide_failure() {
    use openproxy_types::combos::ComboTarget;
    use openproxy_types::ids::{ComboId, ComboTargetId, ModelRowId, ProviderId};
    use openproxy_types::providers::RateLimitScope;

    let mut target = ComboTarget {
        id: ComboTargetId(1),
        combo_id: ComboId(1),
        provider_id: ProviderId::new("minimax"),
        account_id: Some(openproxy_types::AccountId(204)),
        model_row_id: Some(ModelRowId(1736)),
        sub_combo_id: None,
        priority_order: 1,
        weight: 1,
        active: true,
        rate_limit_scope: RateLimitScope::Account,
        cooldown_mode: None,
        cooldown_base_secs: None,
        cooldown_max_secs: None,
        cooldown_factor: None,
        thinking_effort: None,
        description: None,
        selected_accounts: None,
        client_profile: None,
        reserve: false,
        inherited_target_id: None,
    };

    // 429 on RateLimitScope::Account must NOT be considered model-wide
    let rate_limit_err = CoreError::RateLimited {
        provider: "minimax".into(),
        retry_after_ms: 300000,
        is_proxy_rotated: false,
    };
    assert!(!is_model_wide_failure(&target, &rate_limit_err));

    // 429 on RateLimitScope::Model MUST be considered model-wide
    target.rate_limit_scope = RateLimitScope::Model;
    assert!(is_model_wide_failure(&target, &rate_limit_err));

    // 404 ModelNotFound is always model-wide
    let not_found_err = CoreError::ModelNotFound {
        provider: "minimax".into(),
        model: "unknown-model".into(),
    };
    assert!(is_model_wide_failure(&target, &not_found_err));
}

#[test]
fn test_parse_retry_after_ms_caps_overflow_values() {
    for huge in ["1e16", "999999999999999"] {
        let parsed = parse_retry_after_ms(huge).expect("huge numeric Retry-After should cap");
        assert!(
            parsed <= MAX_RETRY_AFTER_MS,
            "expected {huge} to cap at <= {MAX_RETRY_AFTER_MS}, got {parsed}"
        );
        assert_eq!(parsed, MAX_RETRY_AFTER_MS);
    }
}
