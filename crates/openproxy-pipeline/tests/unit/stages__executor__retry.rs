use super::is_predictive_ttft_cut;

#[test]
fn streaming_ttft_cuts_are_recognized() {
    // `map_upstream_stream_error` renames Headers → "ttft".
    assert!(is_predictive_ttft_cut("ttft"));
}

#[test]
fn unary_headers_cuts_are_recognized() {
    assert!(is_predictive_ttft_cut("headers"));
}

#[test]
fn other_phases_are_not_ttft_cuts() {
    // The idle-chunk phase has its own budget path; dns/dial/tls/write
    // and the total ceiling are global timeouts, never relaxed.
    for phase in [
        "dns",
        "dial",
        "tls",
        "write",
        "body",
        "total",
        "idle_chunk",
        "",
    ] {
        assert!(!is_predictive_ttft_cut(phase), "{phase}");
    }
}

#[test]
fn proxy_rotated_retries_are_capped_and_paced() {
    let policy =
        super::RetryPolicy::from_config(&openproxy_types::config::RetriesConfig::default());
    let rate_limited = openproxy_types::CoreError::RateLimited {
        provider: "openai".to_string(),
        retry_after_ms: 0,
        is_proxy_rotated: true,
    };
    assert!(super::should_retry_target(
        &rate_limited,
        11,
        &policy,
        false
    ));
    assert!(!super::should_retry_target(
        &rate_limited,
        12,
        &policy,
        false
    ));

    let fallback_delay = super::resolve_base_retry_delay(&policy, 99, true);
    assert_eq!(fallback_delay, Some(super::MIN_PROXY_ROTATED_DELAY));

    let upstream_429 = openproxy_types::CoreError::UpstreamError {
        provider: "openai".to_string(),
        model: "gpt-4o".to_string(),
        status: 429,
        body: "rate limited".to_string(),
        class: openproxy_types::UpstreamErrorClass::ResourceExhausted,
        is_hard_skip: false,
        is_proxy_rotated: true,
    };
    let delay = super::calculate_upstream_delay(&upstream_429, std::time::Duration::from_secs(1));
    assert_eq!(delay, super::MIN_PROXY_ROTATED_DELAY);
    assert!(delay >= std::time::Duration::from_millis(50));
}
