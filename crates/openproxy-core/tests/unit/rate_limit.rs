use super::*;

#[test]
fn global_cap_refuses_once_the_proxy_is_full() {
    // 5 slots per key but only 3 proxy-wide: the global ceiling must win.
    let limiter = InFlightLimiter::with_global_limit(5, 3);
    let a = RateLimitKey::Key(ApiKeyId(1));
    let b = RateLimitKey::Key(ApiKeyId(2));

    let g1 = limiter.try_acquire(a).expect("1st");
    let _g2 = limiter.try_acquire(b).expect("2nd (other key)");
    let _g3 = limiter.try_acquire(a).expect("3rd");
    assert_eq!(limiter.global_active(), 3);
    // Global is full even though neither key is at its per-key cap.
    assert!(limiter.try_acquire(b).is_none(), "global ceiling blocks");
    assert!(limiter.try_acquire(a).is_none(), "global ceiling blocks");

    drop(g1);
    assert_eq!(limiter.global_active(), 2);
    let _g4 = limiter.try_acquire(b).expect("slot freed proxy-wide");
    assert_eq!(limiter.global_active(), 3);
}

#[test]
fn per_key_cap_is_fairness_not_a_global_lock() {
    // 2 per key, 10 global: one busy key cannot starve another.
    let limiter = InFlightLimiter::with_global_limit(2, 10);
    let a = RateLimitKey::Key(ApiKeyId(1));
    let b = RateLimitKey::Key(ApiKeyId(2));

    let _a1 = limiter.try_acquire(a).expect("a1");
    let _a2 = limiter.try_acquire(a).expect("a2");
    assert!(limiter.try_acquire(a).is_none(), "a is at its own cap");
    // b is unaffected.
    let _b1 = limiter.try_acquire(b).expect("b1 while a is saturated");
    assert_eq!(limiter.global_active(), 3);
}

#[test]
fn caps_are_retunable_live_without_dropping_in_flight() {
    let limiter = InFlightLimiter::with_global_limit(2, 4);
    let key = RateLimitKey::Key(ApiKeyId(9));
    let held = limiter.try_acquire(key).expect("held slot");

    limiter.set_max_concurrent_per_key(1);
    limiter.set_max_concurrent_global(1);
    assert_eq!(limiter.max_concurrent_per_key(), 1);
    assert_eq!(limiter.max_concurrent_global(), 1);
    // The already-held slot survives; new ones are refused.
    assert_eq!(limiter.global_active(), 1);
    assert!(limiter.try_acquire(key).is_none());

    drop(held);
    assert_eq!(limiter.global_active(), 0);
    limiter.set_max_concurrent_per_key(8);
    limiter.set_max_concurrent_global(16);
    let _again = limiter.try_acquire(key).expect("after raising the caps");
}

#[test]
fn inflight_limiter_caps_concurrency_and_releases() {
    let limiter = InFlightLimiter::new(3);
    let key = RateLimitKey::Key(ApiKeyId(7));

    let g1 = limiter.try_acquire(key).expect("first slot");
    let _g2 = limiter.try_acquire(key).expect("second slot");
    let g3 = limiter.try_acquire(key).expect("third slot");
    assert!(limiter.try_acquire(key).is_none(), "4th concurrent blocked");
    assert_eq!(limiter.active(key), 3);

    drop(g1);
    drop(g3);
    assert_eq!(limiter.active(key), 1);

    let _g4 = limiter.try_acquire(key).expect("slot freed after drop");
    drop(_g2);
    drop(_g4);
    assert_eq!(limiter.active(key), 0, "map entry removed at zero");
}

#[test]
fn inflight_limiter_keys_are_independent() {
    let limiter = InFlightLimiter::new(1);
    let k1 = RateLimitKey::Key(ApiKeyId(1));
    let k2 = RateLimitKey::Key(ApiKeyId(2));
    let _g1 = limiter.try_acquire(k1).expect("k1 slot");
    assert!(limiter.try_acquire(k1).is_none());
    assert!(limiter.try_acquire(k2).is_some(), "k2 unaffected");
}

#[test]
fn allows_up_to_limit() {
    let rl = SlidingWindowRateLimiter::new(RateLimitConfig {
        max_requests: 3,
        window: Duration::from_mins(1),
        ..Default::default()
    });
    let key = RateLimitKey::Key(ApiKeyId(1));
    assert!(rl.check(key));
    assert!(rl.check(key));
    assert!(rl.check(key));
    assert!(!rl.check(key)); // 4th request blocked
}

#[test]
fn different_keys_independent() {
    let rl = SlidingWindowRateLimiter::new(RateLimitConfig {
        max_requests: 2,
        window: Duration::from_mins(1),
        ..Default::default()
    });
    let key1 = RateLimitKey::Key(ApiKeyId(1));
    let key2 = RateLimitKey::Key(ApiKeyId(2));
    assert!(rl.check(key1));
    assert!(rl.check(key1));
    assert!(!rl.check(key1)); // key1 blocked
    assert!(rl.check(key2)); // key2 still ok
    assert!(rl.check(key2));
    assert!(!rl.check(key2)); // key2 blocked
}

#[test]
fn window_resets_after_expiry() {
    let rl = SlidingWindowRateLimiter::new(RateLimitConfig {
        max_requests: 1,
        window: Duration::from_millis(50),
        ..Default::default()
    });
    let key = RateLimitKey::Key(ApiKeyId(1));
    assert!(rl.check(key));
    assert!(!rl.check(key)); // blocked
    std::thread::sleep(Duration::from_millis(60));
    assert!(rl.check(key)); // window reset
}

#[test]
fn bounds_memory_growth() {
    let rl = SlidingWindowRateLimiter::new(RateLimitConfig {
        max_requests: 1,
        window: Duration::from_mins(1),
        max_capacity: 2,
    });

    let key1 = RateLimitKey::Key(ApiKeyId(1));
    let key2 = RateLimitKey::Key(ApiKeyId(2));
    let key3 = RateLimitKey::Key(ApiKeyId(3));

    // Two keys within capacity
    assert!(rl.check(key1));
    assert!(rl.check(key2));
    assert_eq!(rl.windows.len(), 2);

    // The third key triggers cleanup; none expired, so the lowest-count
    // entries (key1, key2 with count=1) are evicted to make room for key3.
    assert!(rl.check(key3));
    assert_eq!(rl.windows.len(), 1); // Only key3 remains
}

/// Regression: a flood of unique keys MUST NOT wipe the counter of a key
/// that was already throttled. Previously the overflow branch called
/// `self.windows.clear()`, which let a throttled key back in after the
/// flood crested `max_capacity`.
#[test]
fn throttle_survives_spoofed_key_flood() {
    let rl = SlidingWindowRateLimiter::new(RateLimitConfig {
        max_requests: 10,
        window: Duration::from_secs(60),
        max_capacity: 100,
    });

    // Trip the throttle for `blocked_key` (count reaches max=10).
    let blocked_key = RateLimitKey::Key(ApiKeyId(1));
    for _ in 0..10 {
        assert!(rl.check(blocked_key));
    }
    assert!(!rl.check(blocked_key), "blocked at budget");

    // Flood with unique keys. Each flood key has count=1 (below max=10),
    // so eviction drops THEM, not `blocked_key` (count=10 = max).
    for i in 2..200i64 {
        let k = RateLimitKey::Key(ApiKeyId(i));
        let _ = rl.check(k);
    }

    // The throttled key MUST still be throttled after the flood.
    assert!(
        !rl.check(blocked_key),
        "BLOCKED key must remain blocked after spoofed-key flood — clear() regression"
    );
}

#[test]
fn evict_oldest_throttled_evicts_oldest_and_keeps_newest() {
    let rl = SlidingWindowRateLimiter::new(RateLimitConfig {
        max_requests: 1,
        window: Duration::from_secs(60),
        max_capacity: 10,
    });

    let old1 = RateLimitKey::Key(ApiKeyId(1));
    let old2 = RateLimitKey::Key(ApiKeyId(2));
    let new1 = RateLimitKey::Key(ApiKeyId(3));
    let new2 = RateLimitKey::Key(ApiKeyId(4));

    assert!(rl.check(old1));
    assert!(rl.check(old2));
    std::thread::sleep(Duration::from_millis(15));
    assert!(rl.check(new1));
    assert!(rl.check(new2));

    rl.evict_oldest_throttled_windows(2);

    assert!(
        !rl.windows.contains_key(&old1),
        "oldest entry 1 should be evicted"
    );
    assert!(
        !rl.windows.contains_key(&old2),
        "oldest entry 2 should be evicted"
    );
    assert!(
        rl.windows.contains_key(&new1),
        "newest entry 1 should be kept"
    );
    assert!(
        rl.windows.contains_key(&new2),
        "newest entry 2 should be kept"
    );
    assert!(!rl.check(new1), "newest entry 1 must remain throttled");
    assert!(!rl.check(new2), "newest entry 2 must remain throttled");
}

#[test]
fn concurrent_burst_sliding_window_and_inflight_enforce_exact_caps() {
    use std::sync::{Arc, Barrier};

    const THREADS: usize = 16;
    const WINDOW_CAP: u32 = 5;
    const INFLIGHT_CAP: usize = 4;

    let rl = Arc::new(SlidingWindowRateLimiter::new(RateLimitConfig {
        max_requests: WINDOW_CAP,
        window: Duration::from_secs(60),
        max_capacity: 64,
    }));
    let key = RateLimitKey::Key(ApiKeyId(42));
    let barrier = Arc::new(Barrier::new(THREADS));
    let mut handles = Vec::with_capacity(THREADS);
    for _ in 0..THREADS {
        let rl = Arc::clone(&rl);
        let barrier = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            usize::from(rl.check(key))
        }));
    }
    let admitted: usize = handles.into_iter().map(|h| h.join().unwrap()).sum();
    assert_eq!(
        admitted, WINDOW_CAP as usize,
        "SlidingWindowRateLimiter must never oversubscribe under concurrent burst"
    );

    let inflight = Arc::new(InFlightLimiter::with_global_limit(
        INFLIGHT_CAP,
        INFLIGHT_CAP,
    ));
    let b2 = Arc::new(Barrier::new(THREADS));
    let mut inflight_handles = Vec::with_capacity(THREADS);
    for _ in 0..THREADS {
        let lim = Arc::clone(&inflight);
        let b2 = Arc::clone(&b2);
        inflight_handles.push(std::thread::spawn(move || {
            b2.wait();
            lim.try_acquire(key)
        }));
    }
    // Hold every acquired guard until all threads complete so no permit is
    // recycled mid-burst.
    let guards: Vec<_> = inflight_handles
        .into_iter()
        .filter_map(|h| h.join().unwrap())
        .collect();
    assert_eq!(
        guards.len(),
        INFLIGHT_CAP,
        "InFlightLimiter must never oversubscribe under concurrent burst"
    );
    assert!(
        inflight.try_acquire(key).is_none(),
        "InFlightLimiter must reject additional acquires while at cap"
    );
    drop(guards);
    assert!(
        inflight.try_acquire(key).is_some(),
        "InFlightLimiter must release permits once guards are dropped"
    );
}

#[test]
fn inflight_byte_budget_reserves_enforces_ceiling_and_releases_on_drop() {
    let budget = InFlightByteBudget::new(1024);
    assert_eq!(budget.max_bytes(), 1024);
    assert_eq!(budget.current_bytes(), 0);

    let g0 = budget.try_reserve(0).expect("0-byte reservation succeeds");
    assert_eq!(g0.reserved_bytes(), 0);
    assert_eq!(budget.current_bytes(), 0);

    let g1 = budget.try_reserve(600).expect("first 600 bytes");
    assert_eq!(g1.reserved_bytes(), 600);
    assert_eq!(budget.current_bytes(), 600);

    let g2 = budget.try_reserve(424).expect("remaining 424 bytes");
    assert_eq!(budget.current_bytes(), 1024);

    assert!(
        budget.try_reserve(1).is_none(),
        "reservation exceeding max_bytes must fail"
    );
    assert!(
        budget.try_reserve(0).is_some(),
        "0-byte reservation succeeds even at ceiling"
    );

    drop(g1);
    assert_eq!(budget.current_bytes(), 424);

    let g3 = budget
        .try_reserve(600)
        .expect("freed 600 bytes available again");
    assert_eq!(budget.current_bytes(), 1024);

    drop(g0);
    drop(g2);
    drop(g3);
    assert_eq!(budget.current_bytes(), 0);
}

#[test]
fn inflight_byte_budget_releases_on_panic_unwind() {
    let budget = InFlightByteBudget::new(1024);
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _guard = budget.try_reserve(512).expect("reserve before panic");
        assert_eq!(budget.current_bytes(), 512);
        panic!("simulated handler panic");
    }));
    assert!(panicked.is_err(), "closure must have panicked");
    assert_eq!(
        budget.current_bytes(),
        0,
        "guard Drop must release reserved bytes during unwind"
    );
    let _after = budget
        .try_reserve(1024)
        .expect("full budget available after panic unwind");
}

#[test]
fn inflight_byte_budget_rejects_usize_max_overflow() {
    let huge = InFlightByteBudget::new(usize::MAX);
    let g1 = huge.try_reserve(100).expect("initial 100 bytes");
    assert!(
        huge.try_reserve(usize::MAX).is_none(),
        "usize::MAX must fail checked_add without wrapping"
    );
    assert!(
        huge.try_reserve(usize::MAX - 50).is_none(),
        "near-usize::MAX must fail checked_add without wrapping"
    );
    assert_eq!(huge.current_bytes(), 100);
    drop(g1);
    assert_eq!(huge.current_bytes(), 0);

    let small = InFlightByteBudget::new(1024);
    assert!(small.try_reserve(usize::MAX).is_none());
    assert_eq!(small.current_bytes(), 0);
}

#[test]
fn inflight_byte_budget_concurrent_threads_never_oversubscribe() {
    use std::sync::{Arc, Barrier};

    const THREADS: usize = 16;
    const CHUNK: usize = 1024;
    const CAP_CHUNKS: usize = 4;

    let budget = Arc::new(InFlightByteBudget::new(CHUNK * CAP_CHUNKS));
    let barrier = Arc::new(Barrier::new(THREADS));
    let mut handles = Vec::with_capacity(THREADS);
    for _ in 0..THREADS {
        let budget = Arc::clone(&budget);
        let barrier = Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            barrier.wait();
            budget.try_reserve(CHUNK)
        }));
    }
    let guards: Vec<_> = handles
        .into_iter()
        .filter_map(|h| h.join().unwrap())
        .collect();
    assert_eq!(
        guards.len(),
        CAP_CHUNKS,
        "concurrent callers must never exceed max_bytes"
    );
    assert_eq!(budget.current_bytes(), CHUNK * CAP_CHUNKS);
    assert!(budget.try_reserve(1).is_none());

    drop(guards);
    assert_eq!(budget.current_bytes(), 0);
}
