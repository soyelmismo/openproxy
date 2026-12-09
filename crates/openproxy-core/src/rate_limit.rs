//! Simple per-key rate limiter using a sliding window.
//!
//! Not a token bucket: a "max N requests per minute per API key" guard backed by
//! a DashMap for O(1) lookups, with entries cleaned lazily on insert.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use dashmap::DashMap;
use openproxy_types::ids::ApiKeyId;

/// Key identifying a rate limit bucket without string allocations on the hot path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RateLimitKey {
    Key(ApiKeyId),
    Ip(std::net::IpAddr),
}

/// Configuration for the rate limiter.
#[derive(Clone)]
pub struct RateLimitConfig {
    /// Maximum requests per window per key.
    pub max_requests: u32,
    /// Window duration.
    pub window: Duration,
    /// Maximum capacity of the rate limiter's internal storage map.
    pub max_capacity: usize,
}

impl Default for RateLimitConfig {
    fn default() -> Self {
        Self {
            max_requests: 60, // 60 requests per minute per key
            window: Duration::from_mins(1),
            max_capacity: 100_000,
        }
    }
}

pub trait RateLimiter: Send + Sync {
    /// Check if a request from `key` is allowed. Returns `true` if
    /// allowed, `false` if rate-limited.
    fn check(&self, key: RateLimitKey) -> bool;

    /// Remove expired entries. Call periodically to prevent unbounded
    /// growth (e.g. every 5 minutes).
    fn cleanup(&self);
}

struct EvictGuard<'a>(&'a AtomicBool);

impl Drop for EvictGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// A per-key rate limiter. Keyed on [`RateLimitKey`] (typically the API key id
/// or the client IP).
pub struct SlidingWindowRateLimiter {
    config: RateLimitConfig,
    /// Map of key -> (count, window_start).
    windows: Arc<DashMap<RateLimitKey, (u32, Instant)>>,
    /// Approximate entry count to avoid scanning all DashMap shards per new key.
    count: AtomicUsize,
    /// Single-flight guard serializing capacity eviction.
    evicting: AtomicBool,
}

impl SlidingWindowRateLimiter {
    pub fn new(config: RateLimitConfig) -> Self {
        Self {
            config,
            windows: Arc::new(DashMap::new()),
            count: AtomicUsize::new(0),
            evicting: AtomicBool::new(false),
        }
    }

    /// Drop the `n` window entries with the LOWEST request count, but ONLY
    /// those that have not yet tripped the rate limit (`count < max`).
    fn evict_lowest_count_windows(&self, n: usize) {
        if n == 0 {
            return;
        }
        let max = self.config.max_requests;
        let mut lowest: Vec<(u32, RateLimitKey)> = self
            .windows
            .iter()
            .filter(|e| e.value().0 < max) // never evict a throttled entry
            .map(|e| (e.value().0, *e.key()))
            .collect();
        if lowest.len() > n {
            lowest.select_nth_unstable_by_key(n, |a| a.0);
            lowest.truncate(n);
        }
        let mut removed = 0usize;
        for (_, key) in lowest {
            if self.windows.remove(&key).is_some() {
                removed += 1;
            }
        }
        if removed > 0 {
            let _ = self
                .count
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |c| {
                    Some(c.saturating_sub(removed))
                });
        }
    }

    /// Last-resort eviction when the map is still full after `cleanup` and
    /// `evict_lowest_count_windows` (i.e. every entry is currently throttled).
    fn evict_oldest_throttled_windows(&self, n: usize) {
        if n == 0 {
            return;
        }
        let now = Instant::now();
        let mut oldest: Vec<(Duration, RateLimitKey)> = self
            .windows
            .iter()
            .map(|e| (now.duration_since(e.value().1), *e.key()))
            .collect();
        if oldest.len() > n {
            oldest.select_nth_unstable_by_key(n, |b| std::cmp::Reverse(b.0));
            oldest.truncate(n);
        }
        let mut removed = 0usize;
        for (_, key) in oldest {
            if self.windows.remove(&key).is_some() {
                removed += 1;
            }
        }
        if removed > 0 {
            let _ = self
                .count
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |c| {
                    Some(c.saturating_sub(removed))
                });
        }
    }
}

impl RateLimiter for SlidingWindowRateLimiter {
    fn check(&self, key: RateLimitKey) -> bool {
        use dashmap::mapref::entry::Entry;
        let now = Instant::now();
        let max = self.config.max_requests;
        let window = self.config.window;

        if self.count.load(Ordering::Relaxed) >= self.config.max_capacity
            && !self.windows.contains_key(&key)
            && self
                .evicting
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        {
            let _guard = EvictGuard(&self.evicting);
            self.cleanup();
            if self.count.load(Ordering::Relaxed) >= self.config.max_capacity {
                self.evict_lowest_count_windows(10_000);
                if self.count.load(Ordering::Relaxed) >= self.config.max_capacity {
                    self.evict_oldest_throttled_windows(1_000);
                }
            }
        }

        match self.windows.entry(key) {
            Entry::Occupied(mut o) => {
                let (count, start) = o.get_mut();
                if now.duration_since(*start) >= window {
                    *count = 1;
                    *start = now;
                    true
                } else if *count < max {
                    *count += 1;
                    true
                } else {
                    false
                }
            }
            Entry::Vacant(v) => {
                if max == 0 {
                    return false;
                }
                v.insert((1, now));
                self.count.fetch_add(1, Ordering::Relaxed);
                true
            }
        }
    }

    fn cleanup(&self) {
        let now = Instant::now();
        let window = self.config.window;
        self.windows
            .retain(|_, (_, start)| now.duration_since(*start) < window);
        let len = self.windows.len();
        self.count.store(len, Ordering::Relaxed);
        if len.saturating_mul(4) < self.windows.capacity() {
            self.windows.shrink_to_fit();
        }
    }
}

/// Default cap on concurrently in-flight requests per rate-limit key
/// (API key or client IP).
pub const DEFAULT_MAX_CONCURRENT_PER_KEY: usize = 10;

/// Default cap on concurrently in-flight requests across the whole proxy.
pub const DEFAULT_MAX_CONCURRENT_GLOBAL: usize = 512;

struct InFlightInner {
    in_flight: DashMap<RateLimitKey, usize>,
    global: AtomicUsize,
}

/// Tracks the number of concurrently in-flight requests per [`RateLimitKey`].
pub struct InFlightLimiter {
    max_per_key: AtomicUsize,
    max_global: AtomicUsize,
    inner: Arc<InFlightInner>,
}

/// Releases one in-flight slot when dropped.
pub struct InFlightGuard {
    key: RateLimitKey,
    inner: Arc<InFlightInner>,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        use dashmap::mapref::entry::Entry;
        self.inner.global.fetch_sub(1, Ordering::AcqRel);
        match self.inner.in_flight.entry(self.key) {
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

impl InFlightLimiter {
    pub fn new(max_concurrent_per_key: usize) -> Self {
        Self::with_global_limit(max_concurrent_per_key, DEFAULT_MAX_CONCURRENT_GLOBAL)
    }

    /// Construct with explicit per-key and proxy-wide caps.
    pub fn with_global_limit(max_concurrent_per_key: usize, max_concurrent_global: usize) -> Self {
        Self {
            max_per_key: AtomicUsize::new(max_concurrent_per_key.max(1)),
            max_global: AtomicUsize::new(max_concurrent_global.max(1)),
            inner: Arc::new(InFlightInner {
                in_flight: DashMap::with_shard_amount(32),
                global: AtomicUsize::new(0),
            }),
        }
    }

    /// Current per-key concurrency cap.
    pub fn max_concurrent_per_key(&self) -> usize {
        self.max_per_key.load(Ordering::Relaxed)
    }

    /// Current proxy-wide concurrency cap.
    pub fn max_concurrent_global(&self) -> usize {
        self.max_global.load(Ordering::Relaxed)
    }

    /// Total requests currently in flight across every key.
    pub fn global_active(&self) -> usize {
        self.inner.global.load(Ordering::Relaxed)
    }

    /// Retune the per-key cap live.
    pub fn set_max_concurrent_per_key(&self, max_concurrent_per_key: usize) {
        self.max_per_key
            .store(max_concurrent_per_key.max(1), Ordering::Relaxed);
    }

    /// Retune the proxy-wide cap live.
    pub fn set_max_concurrent_global(&self, max_concurrent_global: usize) {
        self.max_global
            .store(max_concurrent_global.max(1), Ordering::Relaxed);
    }

    /// Number of requests currently in flight for `key`.
    pub fn active(&self, key: RateLimitKey) -> usize {
        self.inner.in_flight.get(&key).map_or(0, |e| *e.value())
    }

    /// Acquire one in-flight slot for `key`, or `None` when the key already
    /// holds `max_concurrent_per_key` requests.
    pub fn try_acquire(&self, key: RateLimitKey) -> Option<InFlightGuard> {
        use dashmap::mapref::entry::Entry;
        let max = self.max_per_key.load(Ordering::Relaxed);
        let global_max = self.max_global.load(Ordering::Relaxed);

        if max == 0 {
            return None;
        }
        // Reserve the proxy-wide slot atomically via CAS so concurrent callers on
        // distinct keys cannot slip past `global_max`.
        if self
            .inner
            .global
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
                (cur < global_max).then_some(cur + 1)
            })
            .is_err()
        {
            return None;
        }
        match self.inner.in_flight.entry(key) {
            Entry::Occupied(mut o) => {
                if *o.get() >= max {
                    self.inner.global.fetch_sub(1, Ordering::AcqRel);
                    None
                } else {
                    *o.get_mut() += 1;
                    Some(InFlightGuard {
                        key,
                        inner: Arc::clone(&self.inner),
                    })
                }
            }
            Entry::Vacant(v) => {
                v.insert(1);
                Some(InFlightGuard {
                    key,
                    inner: Arc::clone(&self.inner),
                })
            }
        }
    }
}

/// Proxy-wide shared budget bounding the total estimated bytes of in-flight
/// requests across all concurrent clients.
#[derive(Debug)]
pub struct InFlightByteBudget {
    current: Arc<AtomicUsize>,
    max_bytes: usize,
}

/// RAII reservation against an [`InFlightByteBudget`]. Releases its reserved
/// bytes automatically on drop (including early returns, stream disconnects,
/// or task panics).
#[derive(Debug)]
#[must_use = "dropping the guard immediately releases the reserved byte budget"]
pub struct InFlightByteGuard {
    current: Arc<AtomicUsize>,
    reserved: usize,
}

impl InFlightByteGuard {
    /// Number of bytes held by this reservation.
    pub fn reserved_bytes(&self) -> usize {
        self.reserved
    }
}

impl Drop for InFlightByteGuard {
    fn drop(&mut self) {
        if self.reserved == 0 {
            return;
        }
        let _ = self
            .current
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |cur| {
                debug_assert!(
                    cur >= self.reserved,
                    "InFlightByteGuard underflow: cur={cur} < reserved={}",
                    self.reserved
                );
                Some(cur.saturating_sub(self.reserved))
            });
    }
}

impl InFlightByteBudget {
    /// Construct a new in-flight byte budget capped at `max_bytes`.
    pub fn new(max_bytes: usize) -> Self {
        Self {
            current: Arc::new(AtomicUsize::new(0)),
            max_bytes,
        }
    }

    /// Atomically reserve `bytes` from the shared budget.
    ///
    /// Returns `Some(InFlightByteGuard)` when `current + bytes <= max_bytes`
    /// without integer overflow, or `None` when the reservation would exceed
    /// the budget or overflow `usize`. A zero-byte reservation always succeeds.
    pub fn try_reserve(&self, bytes: usize) -> Option<InFlightByteGuard> {
        if bytes == 0 {
            return Some(InFlightByteGuard {
                current: Arc::clone(&self.current),
                reserved: 0,
            });
        }
        let mut cur = self.current.load(Ordering::Acquire);
        loop {
            let next = cur.checked_add(bytes)?;
            if next > self.max_bytes {
                return None;
            }
            match self
                .current
                .compare_exchange(cur, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => {
                    return Some(InFlightByteGuard {
                        current: Arc::clone(&self.current),
                        reserved: bytes,
                    });
                }
                Err(observed) => cur = observed,
            }
        }
    }

    /// Bytes currently reserved across all active guards.
    pub fn current_bytes(&self) -> usize {
        self.current.load(Ordering::Acquire)
    }

    /// Maximum bytes allowed concurrently in flight.
    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }
}

#[cfg(test)]
#[path = "../tests/unit/rate_limit.rs"]
mod tests;
