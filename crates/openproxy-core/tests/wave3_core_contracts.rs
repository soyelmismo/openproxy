//! Wave 3 integration and contract tests for `openproxy-core`:
//! - Adversarial WebM/Matroska EBML VINT edge cases in `probe_duration_ms`
//! - Saturation and oldest-window eviction contracts in `SlidingWindowRateLimiter`

use std::time::Duration;

use openproxy_core::audio_duration::probe_duration_ms;
use openproxy_core::rate_limit::{
    RateLimitConfig, RateLimitKey, RateLimiter, SlidingWindowRateLimiter,
};
use openproxy_types::ids::ApiKeyId;

fn build_webm_with_segment_size(segment_size_vint: &[u8], duration_ms: f32) -> Vec<u8> {
    let mut info_body = Vec::new();
    // TimestampScale (0x2AD7B1), 3-byte uint = 1_000_000 ns (1 ms).
    info_body.extend_from_slice(&[0x2A, 0xD7, 0xB1, 0x83, 0x0F, 0x42, 0x40]);
    // Duration (0x4489), 4-byte IEEE 754 float.
    info_body.extend_from_slice(&[0x44, 0x89, 0x84]);
    info_body.extend_from_slice(&duration_ms.to_be_bytes());

    let mut buf = Vec::new();
    // EBML header (0x1A45DFA3) with 1-byte zero size (0x80).
    buf.extend_from_slice(&[0x1A, 0x45, 0xDF, 0xA3, 0x80]);
    // Segment (0x18538067) with caller-provided VINT size.
    buf.extend_from_slice(&[0x18, 0x53, 0x80, 0x67]);
    buf.extend_from_slice(segment_size_vint);
    // Info (0x1549A966) with 1-byte VINT size.
    buf.extend_from_slice(&[0x15, 0x49, 0xA9, 0x66]);
    let info_len = u8::try_from(info_body.len()).unwrap_or(0);
    buf.push(0x80 | info_len);
    buf.extend_from_slice(&info_body);
    buf
}

#[test]
fn webm_probe_duration_handles_8byte_unknown_segment_vint() {
    let unknown_8byte = [0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF];
    let buf = build_webm_with_segment_size(&unknown_8byte, 12_500.0);
    assert_eq!(probe_duration_ms(&buf), Some(12_500));
}

#[test]
fn webm_probe_duration_handles_8byte_finite_segment_vint() {
    // Info element is 4 (ID) + 1 (size) + 14 (body) = 19 (0x13) bytes.
    let finite_8byte = [0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x13];
    let buf = build_webm_with_segment_size(&finite_8byte, 4_250.0);
    assert_eq!(probe_duration_ms(&buf), Some(4_250));
}

#[test]
fn webm_probe_duration_rejects_malformed_zero_vint_and_truncations_without_panic() {
    // Truncated prefixes 0..=16 bytes of a valid WebM container must never panic.
    let unknown_8byte = [0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF];
    let valid = build_webm_with_segment_size(&unknown_8byte, 3_000.0);
    for len in 0..=16 {
        assert_eq!(
            probe_duration_ms(&valid[..len]),
            None,
            "truncated WebM of length {len} must return None"
        );
    }

    // Zero VINT byte (0x00) as EBML header size.
    let zero_hdr_size = [
        0x1A, 0x45, 0xDF, 0xA3, 0x00, 0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
        0xFF, 0xFF,
    ];
    assert_eq!(probe_duration_ms(&zero_hdr_size), None);

    // Zero VINT byte (0x00) as Segment size.
    let zero_seg_size = [
        0x1A, 0x45, 0xDF, 0xA3, 0x80, 0x18, 0x53, 0x80, 0x67, 0x00, 0x15, 0x49, 0xA9, 0x66, 0x80,
    ];
    assert_eq!(probe_duration_ms(&zero_seg_size), None);

    // 8-byte unknown Segment size with no Info body.
    let empty_unknown_seg = [
        0x1A, 0x45, 0xDF, 0xA3, 0x80, 0x18, 0x53, 0x80, 0x67, 0x01, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
        0xFF, 0xFF,
    ];
    assert_eq!(probe_duration_ms(&empty_unknown_seg), None);
}

#[test]
fn rate_limiter_evicts_oldest_throttled_windows_and_keeps_newest_blocked() {
    // Capacity > 1_000 so last-resort eviction (1_000 entries) drops only the oldest batch
    // and preserves the newest throttled keys.
    let limiter = SlidingWindowRateLimiter::new(RateLimitConfig {
        max_requests: 1,
        window: Duration::from_secs(60),
        max_capacity: 1_100,
    });

    for id in 1..=1_000_i64 {
        assert!(limiter.check(RateLimitKey::Key(ApiKeyId(id))));
    }
    std::thread::sleep(Duration::from_millis(15));
    for id in 1_001..=1_100_i64 {
        assert!(limiter.check(RateLimitKey::Key(ApiKeyId(id))));
    }

    // Trigger capacity overflow with one new key; all 1_100 existing keys are throttled,
    // so the 1_000 oldest (1..=1_000) must be evicted while 1_001..=1_100 remain blocked.
    assert!(limiter.check(RateLimitKey::Key(ApiKeyId(99_999))));

    for id in 1_001..=1_100_i64 {
        assert!(
            !limiter.check(RateLimitKey::Key(ApiKeyId(id))),
            "newest throttled key {id} must remain blocked after oldest eviction"
        );
    }

    // Sample oldest keys were evicted and are accepted again.
    for evicted_id in [1_i64, 500, 1_000] {
        assert!(
            limiter.check(RateLimitKey::Key(ApiKeyId(evicted_id))),
            "oldest key {evicted_id} should have been evicted"
        );
    }
}

#[test]
fn rate_limiter_prefers_evicting_unthrottled_keys_before_throttled_keys() {
    let limiter = SlidingWindowRateLimiter::new(RateLimitConfig {
        max_requests: 2,
        window: Duration::from_secs(60),
        max_capacity: 50,
    });

    let blocked = RateLimitKey::Key(ApiKeyId(1));
    assert!(limiter.check(blocked));
    assert!(limiter.check(blocked));
    assert!(!limiter.check(blocked));

    // Fill remaining capacity with single-hit (unthrottled) keys, then exceed capacity.
    for id in 2..=60_i64 {
        assert!(limiter.check(RateLimitKey::Key(ApiKeyId(id))));
    }

    assert!(
        !limiter.check(blocked),
        "throttled key must stay blocked when unthrottled entries can be evicted"
    );
}
