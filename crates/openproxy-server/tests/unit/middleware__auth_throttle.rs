use super::*;

#[test]
fn budget_blocks_at_threshold_and_success_clears() {
    let limiter = AuthFailureLimiter::new(3, std::time::Duration::from_secs(60));
    let ip: std::net::IpAddr = "203.0.113.9".parse().unwrap();
    for _ in 0..2 {
        limiter.record_failure(ip);
    }
    assert!(!limiter.is_blocked(ip));
    limiter.record_failure(ip);
    assert!(limiter.is_blocked(ip), "blocked at budget");
    limiter.record_success(ip);
    assert!(!limiter.is_blocked(ip), "success clears the budget");
}

#[test]
fn expired_window_no_longer_blocks() {
    let limiter = AuthFailureLimiter::new(1, std::time::Duration::from_millis(20));
    let ip: std::net::IpAddr = "203.0.113.10".parse().unwrap();
    limiter.record_failure(ip);
    assert!(limiter.is_blocked(ip));
    std::thread::sleep(std::time::Duration::from_millis(40));
    assert!(!limiter.is_blocked(ip), "window expiry unblocks");
}
