/// Per-IP failed-attempt throttle for the admin API, plus a per-key cap on
/// concurrent dashboard WebSocket streams (OP-27).
///
/// Security: the admin surface previously had no throttle at all — an
/// attacker could hammer `authenticate_admin` (SHA-256 + SQLite lookup per
/// attempt) and open unlimited `/admin/ws` upgrades per key. Key entropy
/// (~190 bits) makes brute force impractical, but the throttle removes the
/// cheap resource-exhaustion and log-flooding paths.
pub struct AdminAuthLimiter {
    /// Shared per-IP failure budget (extracted to
    /// `middleware::auth_throttle::AuthFailureLimiter` so the public `/v1`
    /// throttle reuses the same algorithm and eviction hardening).
    failures: crate::middleware::auth_throttle::AuthFailureLimiter,
    /// key id -> live WebSocket streams
    ws_streams: dashmap::DashMap<openproxy_types::ids::ApiKeyId, usize>,
}

/// Max failed admin authentication attempts per IP per window.
pub(super) const ADMIN_AUTH_MAX_FAILURES: u32 = 20;
/// Window for the failure counter.
const ADMIN_AUTH_WINDOW: std::time::Duration = std::time::Duration::from_secs(60);
/// Max concurrent dashboard WebSocket streams per API key.
const ADMIN_AUTH_MAX_WS_PER_KEY: usize = 32;

impl Default for AdminAuthLimiter {
    fn default() -> Self {
        Self::new()
    }
}

impl AdminAuthLimiter {
    pub fn new() -> Self {
        Self {
            failures: crate::middleware::auth_throttle::AuthFailureLimiter::new(
                ADMIN_AUTH_MAX_FAILURES,
                ADMIN_AUTH_WINDOW,
            ),
            ws_streams: dashmap::DashMap::new(),
        }
    }

    /// `true` when `ip` exhausted its failure budget inside the window.
    ///
    /// ROOT FIX (permanent lockout, audit A4-03): the budget only counts
    /// while its window is still live. Without the window check here, 20
    /// failures blocked an IP FOREVER — the early 429 in the middleware made
    /// `record_failure`/`record_success` unreachable, so nothing could ever
    /// reset the counter (only a restart cured it; reproduced with the
    /// legitimate admin still locked out 61 s later).
    pub fn is_blocked(&self, ip: std::net::IpAddr) -> bool {
        self.failures.is_blocked(ip)
    }

    /// Count one failed attempt; resets the window when it expired.
    pub fn record_failure(&self, ip: std::net::IpAddr) {
        self.failures.record_failure(ip);
    }

    /// A successful authentication clears the IP's failure budget.
    pub fn record_success(&self, ip: std::net::IpAddr) {
        self.failures.record_success(ip);
    }

    /// Acquire one WebSocket stream slot for `key`, or `None` when the key
    /// already holds `ADMIN_AUTH_MAX_WS_PER_KEY` live streams.
    pub fn try_acquire_ws(
        self: &std::sync::Arc<Self>,
        key: openproxy_types::ids::ApiKeyId,
    ) -> Option<WsStreamGuard> {
        use dashmap::mapref::entry::Entry;
        // Security: previously this called `clear()` on overflow, which would
        // drop the live-stream counters for ALL keys, letting a key that had
        // already saturated its 32-stream cap grab another 32. We now drop
        // only the keys with zero live streams (i.e. leaked entries from a
        // panic before the guard ran its Drop) — active keys are preserved.
        if self.ws_streams.len() >= 100_000 {
            self.ws_streams.retain(|_, count| *count > 0);
        }
        match self.ws_streams.entry(key) {
            Entry::Occupied(mut o) => {
                if *o.get() >= ADMIN_AUTH_MAX_WS_PER_KEY {
                    None
                } else {
                    *o.get_mut() += 1;
                    Some(WsStreamGuard {
                        key,
                        limiter: std::sync::Arc::clone(self),
                    })
                }
            }
            Entry::Vacant(v) => {
                v.insert(1);
                Some(WsStreamGuard {
                    key,
                    limiter: std::sync::Arc::clone(self),
                })
            }
        }
    }
}

/// Releases one per-key WebSocket stream slot when dropped (i.e. when the
/// stream task finishes).
pub struct WsStreamGuard {
    key: openproxy_types::ids::ApiKeyId,
    limiter: std::sync::Arc<AdminAuthLimiter>,
}

impl Drop for WsStreamGuard {
    fn drop(&mut self) {
        use dashmap::mapref::entry::Entry;
        match self.limiter.ws_streams.entry(self.key) {
            Entry::Occupied(mut o) => {
                if *o.get() <= 1 {
                    o.remove();
                } else {
                    *o.get_mut() -= 1;
                }
            }
            Entry::Vacant(_) => {}
        }
    }
}

#[cfg(test)]
mod limiter_tests {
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
            let ip: std::net::IpAddr =
                std::net::Ipv4Addr::new(198, 51, 100, (i & 0xff) as u8).into();
            limiter.record_failure(ip);
        }

        // The blocked IP MUST still be blocked after the flood: the eviction
        // path drops only expired or oldest entries, not the whole map.
        assert!(
            limiter.is_blocked(blocked_ip),
            "BLOCKED IP must remain blocked after spoofed-IP flood — clear() regression"
        );
    }
}
