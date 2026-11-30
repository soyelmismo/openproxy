use super::*;

#[test]
fn admin_auth_failure_throttle_blocks_after_budget() {
    let limiter = std::sync::Arc::new(AdminAuthLimiter::new());
    let ip: std::net::IpAddr = "203.0.113.77".parse().unwrap();
    for _ in 0..ADMIN_AUTH_MAX_FAILURES {
        assert!(!limiter.is_blocked(ip));
        limiter.record_failure(ip);
    }
    assert!(limiter.is_blocked(ip), "blocked at budget");
    limiter.record_success(ip);
    assert!(!limiter.is_blocked(ip), "success clears the budget");
}

/// Root-fix regression (audit A4-03): the block must expire with the
/// window. Before the fix, 20 failures locked an IP out of the admin
/// surface FOREVER (the middleware's early 429 made record_failure and
/// record_success unreachable, so no reset path existed short of a
/// restart).
#[test]
fn admin_auth_failure_throttle_expires_with_the_window() {
    let limiter = std::sync::Arc::new(AdminAuthLimiter::new());
    let ip: std::net::IpAddr = "203.0.113.78".parse().unwrap();
    for _ in 0..ADMIN_AUTH_MAX_FAILURES {
        limiter.record_failure(ip);
    }
    assert!(limiter.is_blocked(ip), "blocked at budget");
    // Age every failure entry past the window, as time would.
    limiter.failures.age_entries_past_window_for_test();
    assert!(
        !limiter.is_blocked(ip),
        "the block must expire with the window instead of locking the IP forever"
    );
}

#[test]
fn ws_per_key_cap_releases_on_drop() {
    let limiter = std::sync::Arc::new(AdminAuthLimiter::new());
    let key = openproxy_types::ids::ApiKeyId(9);
    let guards: Vec<_> = (0..ADMIN_AUTH_MAX_WS_PER_KEY)
        .map(|_| limiter.try_acquire_ws(key).expect("slot"))
        .collect();
    assert!(limiter.try_acquire_ws(key).is_none(), "cap reached");
    drop(guards);
    assert!(limiter.try_acquire_ws(key).is_some(), "released on drop");
}

/// Regression: a flood of unique spoofed-IP failures MUST NOT wipe the
/// failure counter of an already-blocked IP. Previously the overflow
/// branch called `self.failures.clear()`, which let a blocked IP back in
/// after the flood crested 100k entries.
#[test]
fn admin_auth_failure_throttle_survives_spoofed_ip_flood() {
    let limiter = std::sync::Arc::new(AdminAuthLimiter::new());
    let blocked_ip: std::net::IpAddr = "203.0.113.77".parse().unwrap();
    // Trip the throttle for `blocked_ip`.
    for _ in 0..ADMIN_AUTH_MAX_FAILURES {
        limiter.record_failure(blocked_ip);
    }
    assert!(limiter.is_blocked(blocked_ip), "blocked at budget");

    // Flood with 100_001 unique spoofed IPs (use 198.51.100.0/24 + the
    // lower 16 bits as the cycle counter to stay inside TEST-NET-2 so
    // we don't trip real outbound filtering on the test runner).
    for i in 0..100_001u32 {
        let ip: std::net::IpAddr = std::net::Ipv4Addr::new(198, 51, 100, (i & 0xff) as u8).into();
        limiter.record_failure(ip);
    }

    // The blocked IP MUST still be blocked after the flood: the eviction
    // path drops only expired or oldest entries, not the whole map.
    assert!(
        limiter.is_blocked(blocked_ip),
        "BLOCKED IP must remain blocked after spoofed-IP flood — clear() regression"
    );
}
