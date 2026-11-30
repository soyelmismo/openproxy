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

    /// Prune expired auth failure counters and idle WS stream slots, shrinking when sparse.
    pub fn prune_and_shrink(&self) {
        self.failures.prune_and_shrink();
        self.ws_streams.retain(|_, count| *count > 0);
        if self.ws_streams.len().saturating_mul(4) < self.ws_streams.capacity() {
            self.ws_streams.shrink_to_fit();
        }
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
#[path = "../../../tests/unit/handlers__admin__auth_limiter__limiter_tests.rs"]
mod limiter_tests;
