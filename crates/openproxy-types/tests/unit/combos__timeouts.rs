use super::*;
use serde_json::json;

#[test]
fn default_is_empty_and_normalizes_to_none() {
    let empty = ComboTimeoutOverrides::default();
    assert!(empty.is_empty());
    assert_eq!(empty.normalized(), None);

    let one_phase = ComboTimeoutOverrides {
        ttft_ms: Some(30_000),
        ..ComboTimeoutOverrides::default()
    };
    assert!(!one_phase.is_empty());
    assert_eq!(one_phase.normalized(), Some(one_phase));
}

#[test]
fn serde_round_trips_and_omits_unset_phases() {
    let overrides = ComboTimeoutOverrides {
        connect_ms: Some(1_500),
        rotation_budget_ms: Some(45_000),
        ..ComboTimeoutOverrides::default()
    };
    let value = serde_json::to_value(overrides).expect("serialize");
    assert_eq!(
        value,
        json!({ "connect_ms": 1_500, "rotation_budget_ms": 45_000 })
    );
    let parsed: ComboTimeoutOverrides = serde_json::from_value(value).expect("deserialize");
    assert_eq!(parsed, overrides);

    let empty: ComboTimeoutOverrides = serde_json::from_value(json!({})).expect("empty object");
    assert_eq!(empty, ComboTimeoutOverrides::default());
}

#[test]
fn serde_rejects_unknown_phases() {
    let err = serde_json::from_value::<ComboTimeoutOverrides>(
        json!({ "ttft_ms": 10_000, "surprise": 1 }),
    )
    .expect_err("unknown field must be rejected");
    assert!(err.to_string().contains("surprise"));
}

#[test]
fn validate_accepts_bounds_and_rejects_outside_range() {
    assert!(ComboTimeoutOverrides::default().validate().is_ok());

    for good in [MIN_TIMEOUT_OVERRIDE_MS, MAX_TIMEOUT_OVERRIDE_MS] {
        let overrides = ComboTimeoutOverrides {
            total_ms: Some(good),
            ..ComboTimeoutOverrides::default()
        };
        assert!(overrides.validate().is_ok(), "{good} must be accepted");
    }

    for bad in [0, MAX_TIMEOUT_OVERRIDE_MS + 1, u64::MAX] {
        let overrides = ComboTimeoutOverrides {
            idle_chunk_ms: Some(bad),
            ..ComboTimeoutOverrides::default()
        };
        let err = overrides.validate().expect_err("out-of-range must fail");
        assert!(matches!(err, CoreError::Validation(_)));
    }
}
