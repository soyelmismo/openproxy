//! Memory, 10k concurrency, layout, and zero-reallocation regression contracts.

use std::sync::Arc;
use std::time::Duration;

#[cfg(feature = "payments")]
use openproxy_core::api_key_quotas::QuotaCheck;
use openproxy_core::rate_limit::{
    InFlightLimiter, RateLimitConfig, RateLimitKey, RateLimiter, SlidingWindowRateLimiter,
};
use openproxy_core::unary::{MultipartFilePart, MultipartUpstreamPayload, build_multipart_body};
use openproxy_types::ids::ApiKeyId;

#[test]
fn multipart_build_body_exact_capacity_zero_realloc() {
    let boundary = "----OpenProxyFormBoundary0123456789abcdef";

    // Case 1: 1 file, injected model, no extra fields
    let file_a = [0x89u8, b'P', b'N', b'G', 1, 2, 3, 4];
    let body_single = build_multipart_body(
        boundary,
        "whisper-large-v3",
        MultipartUpstreamPayload {
            form_fields: &[],
            files: &[MultipartFilePart {
                field_name: "file",
                file_name: "clip.wav",
                content_type: "audio/wav",
                bytes: &file_a,
            }],
            inject_model_field: true,
        },
    );
    assert_eq!(
        body_single.len(),
        body_single.capacity(),
        "single-file multipart body must match exact precalculated capacity"
    );

    // Case 2: 3 files + multiple extra fields (inject_model_field = false)
    let file_b = vec![0xABu8; 257];
    let file_c = vec![0xCDu8; 1024];
    let fields = vec![
        ("model".to_string(), "gpt-image-1".to_string()),
        ("prompt".to_string(), "a crisp mountain sunrise".to_string()),
        ("size".to_string(), "1024x1024".to_string()),
        ("response_format".to_string(), "b64_json".to_string()),
    ];
    let files = [
        MultipartFilePart {
            field_name: "image[]",
            file_name: "frame_1.png",
            content_type: "image/png",
            bytes: &file_a,
        },
        MultipartFilePart {
            field_name: "image[]",
            file_name: "frame_2.png",
            content_type: "image/png",
            bytes: &file_b,
        },
        MultipartFilePart {
            field_name: "mask",
            file_name: "alpha_mask.png",
            content_type: "image/png",
            bytes: &file_c,
        },
    ];
    let body_multi = build_multipart_body(
        boundary,
        "gpt-image-1",
        MultipartUpstreamPayload {
            form_fields: &fields,
            files: &files,
            inject_model_field: false,
        },
    );
    assert_eq!(
        body_multi.len(),
        body_multi.capacity(),
        "multi-file multipart body must match exact precalculated capacity"
    );

    // Case 3: 3 files + multiple extra fields (inject_model_field = true overriding "model")
    let body_override = build_multipart_body(
        boundary,
        "upstream/override-model",
        MultipartUpstreamPayload {
            form_fields: &fields,
            files: &files,
            inject_model_field: true,
        },
    );
    assert_eq!(
        body_override.len(),
        body_override.capacity(),
        "model-override multipart body must match exact precalculated capacity"
    );
}

#[tokio::test]
async fn rate_limiters_10k_keys_bounded_and_inflight_releases() {
    // 1. SlidingWindowRateLimiter with 10,000 distinct keys under a bounded cap.
    let limiter = SlidingWindowRateLimiter::new(RateLimitConfig {
        max_requests: 5,
        window: Duration::from_secs(60),
        max_capacity: 2_000,
    });
    for i in 1..=10_000i64 {
        assert!(limiter.check(RateLimitKey::Key(ApiKeyId(i))));
    }
    limiter.cleanup();

    // 2. InFlightLimiter with 10,000 concurrent acquire/release operations.
    let inflight = Arc::new(InFlightLimiter::with_global_limit(10, 512));
    let mut join_set = tokio::task::JoinSet::new();
    for worker in 0..20i64 {
        let inflight = Arc::clone(&inflight);
        join_set.spawn(async move {
            for step in 0..500i64 {
                let key = RateLimitKey::Key(ApiKeyId(worker * 1_000 + step));
                let guard = inflight.try_acquire(key);
                assert!(guard.is_some(), "slot must be acquired for key {key:?}");
                if step % 50 == 0 {
                    tokio::task::yield_now().await;
                }
                drop(guard);
            }
        });
    }
    while let Some(res) = join_set.join_next().await {
        res.expect("worker task must not panic");
    }
    assert_eq!(
        inflight.global_active(),
        0,
        "global in-flight count must return to 0 after 10k acquire/release cycles"
    );
    assert_eq!(
        inflight.active(RateLimitKey::Key(ApiKeyId(0))),
        0,
        "per-key in-flight count must return to 0"
    );
}

#[cfg(feature = "payments")]
#[test]
fn quota_check_layout_size_guard() {
    assert!(
        std::mem::size_of::<QuotaCheck>() <= 24,
        "QuotaCheck grew beyond 24 bytes: got {}",
        std::mem::size_of::<QuotaCheck>()
    );
}
