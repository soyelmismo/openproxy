use super::*;

#[test]
fn test_retry_policy_delay() {
    let config = RetriesConfig {
        max_attempts: 3,
        backoff_base_ms: 100,
        backoff_factor: 2,
        backoff_jitter_pct: 0, // no jitter for deterministic test
        idle_chunk_retryable: false,
        combo_max_attempts: 1,
    };
    let policy = RetryPolicy::from_config(&config);

    // 0% jitter configured, so the schedule is exact: 100ms, 200ms, then stop.
    assert_eq!(
        policy.delay_after_attempt(1),
        Some(Duration::from_millis(100))
    );
    assert_eq!(
        policy.delay_after_attempt(2),
        Some(Duration::from_millis(200))
    );
    assert_eq!(policy.delay_after_attempt(3), None);
}
