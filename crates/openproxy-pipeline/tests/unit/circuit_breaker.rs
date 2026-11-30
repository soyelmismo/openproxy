use super::*;

#[test]
fn test_circuit_breaker_transitions() {
    let config = CircuitBreakerConfig {
        failure_threshold: 3,
        unhealthy_duration_ms: 100,
    };
    let cb = CircuitBreakerRegistry::new(&config);
    let key = CircuitBreakerKey::Account(AccountId(1));

    assert_eq!(cb.is_healthy(key), Health::Healthy);

    assert_eq!(cb.record_failure(key), Health::Healthy);
    assert_eq!(cb.record_failure(key), Health::Healthy);

    let outcome = cb.record_failure_outcome(key);
    assert_eq!(outcome.health, Health::Unhealthy);
    assert!(outcome.just_opened);

    assert_eq!(cb.is_healthy(key), Health::Unhealthy);
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(cb.is_healthy(key), Health::Healthy);
}

#[test]
fn test_prune_idle_unhealthy_expired() {
    let config = CircuitBreakerConfig {
        failure_threshold: 1,
        unhealthy_duration_ms: 20,
    };
    let cb = CircuitBreakerRegistry::new(&config);
    let key = CircuitBreakerKey::Account(AccountId(10));

    assert_eq!(cb.record_failure(key), Health::Unhealthy);
    assert_eq!(cb.len(), 1);

    // Actively unhealthy: not prunable yet.
    assert_eq!(cb.prune_idle(Duration::from_millis(0)), 0);
    assert_eq!(cb.len(), 1);

    std::thread::sleep(Duration::from_millis(30));

    // `unhealthy_until` expired and activity is older than max_idle (0ms).
    assert_eq!(cb.prune_idle(Duration::from_millis(0)), 1);
    assert_eq!(cb.len(), 0);
}

#[test]
fn test_is_target_healthy() {
    let config = CircuitBreakerConfig {
        failure_threshold: 1,
        unhealthy_duration_ms: 100,
    };
    let cb = CircuitBreakerRegistry::new(&config);

    let target_no_acc = ComboTarget {
        id: openproxy_types::ids::ComboTargetId(1),
        combo_id: openproxy_types::ids::ComboId(1),
        provider_id: openproxy_types::ids::ProviderId::new("openai"),
        account_id: None,
        model_row_id: None,
        sub_combo_id: None,
        priority_order: 0,
        weight: 1,
        active: true,
        rate_limit_scope: openproxy_types::providers::RateLimitScope::Account,
        cooldown_mode: None,
        cooldown_base_secs: None,
        cooldown_max_secs: None,
        cooldown_factor: None,
        thinking_effort: None,
        description: None,
        selected_accounts: None,
        client_profile: None,
        reserve: false,
        inherited_target_id: None,
    };
    assert!(cb.is_target_healthy(&target_no_acc));

    let mut target_acc = target_no_acc;
    target_acc.account_id = Some(AccountId(42));
    assert!(cb.is_target_healthy(&target_acc));

    let key = CircuitBreakerKey::Account(AccountId(42));
    cb.record_failure(key);
    assert!(!cb.is_target_healthy(&target_acc));
}
