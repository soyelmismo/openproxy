use super::*;

#[test]
fn test_strategy_parse() {
    assert_eq!(Strategy::parse("priority"), Ok(Strategy::Priority));
    assert_eq!(Strategy::parse("round_robin"), Ok(Strategy::RoundRobin));
    assert_eq!(Strategy::parse("shuffle"), Ok(Strategy::Shuffle));
    assert_eq!(
        Strategy::parse("unknown"),
        Err("invalid strategy: unknown".to_string())
    );
}

#[test]
fn test_strategy_as_str() {
    assert_eq!(Strategy::Priority.as_str(), "priority");
    assert_eq!(Strategy::RoundRobin.as_str(), "round_robin");
    assert_eq!(Strategy::Shuffle.as_str(), "shuffle");
}

#[test]
fn test_priority_mode_parse() {
    assert_eq!(PriorityMode::parse("strict"), Ok(PriorityMode::Strict));
    assert_eq!(PriorityMode::parse("lkgp"), Ok(PriorityMode::Lkgp));
    assert_eq!(PriorityMode::parse("weighted"), Ok(PriorityMode::Weighted));
    assert_eq!(
        PriorityMode::parse("least_used"),
        Ok(PriorityMode::LeastUsed)
    );
    assert_eq!(PriorityMode::parse("p2c"), Ok(PriorityMode::P2c));
    assert_eq!(PriorityMode::parse("decision"), Ok(PriorityMode::Decision));
    assert!(PriorityMode::parse("unknown").is_err());
}

#[test]
fn test_priority_mode_as_str() {
    assert_eq!(PriorityMode::Strict.as_str(), "strict");
    assert_eq!(PriorityMode::Lkgp.as_str(), "lkgp");
    assert_eq!(PriorityMode::Weighted.as_str(), "weighted");
    assert_eq!(PriorityMode::LeastUsed.as_str(), "least_used");
    assert_eq!(PriorityMode::P2c.as_str(), "p2c");
    assert_eq!(PriorityMode::Decision.as_str(), "decision");
}

#[test]
fn test_combo_target_cooldown_disabled() {
    let mut target = ComboTarget {
        id: ComboTargetId(1),
        combo_id: ComboId(1),
        provider_id: crate::ProviderId("openai".into()),
        account_id: None,
        model_row_id: None,
        sub_combo_id: None,
        priority_order: 1,
        weight: 1,
        active: true,
        rate_limit_scope: crate::providers::RateLimitScope::Account,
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

    let mut combo = Combo {
        id: ComboId(1),
        name: "test".into(),
        strategy: Strategy::Priority,
        race_size: 1,
        preventive_rate_limit: true,
        created_at: "now".into(),
        context_window: None,
        max_output_tokens: None,
        priority_mode: PriorityMode::Strict,
        cooldown_mode: CooldownMode::Flat,
        cooldown_base_secs: Some(60),
        cooldown_max_secs: None,
        cooldown_factor: None,
        lkgp_exploration_rate: None,
        selection_window_secs: None,
        decision_model: None,
        decision_timeout_ms: None,
        modality_gate: None,
        sanitize_response: None,
        real_model_id: None,
        purge_reasoning: None,
        pricing_input_per_1m: None,
        pricing_output_per_1m: None,
        pricing_cached_per_1m: None,
            pricing_discount_pct: 0.0,
        pricing_schedule: None,
        timeout_overrides: None,
    };

    // Default: inherits combo (Flat 60s) -> not disabled
    assert!(!combo.is_cooldown_disabled());
    assert!(!target.is_cooldown_forced_disabled());
    assert!(!target.is_cooldown_disabled(&combo));

    // Forced disabled on target via CooldownMode::None
    target.cooldown_mode = Some(CooldownMode::None);
    assert!(target.is_cooldown_forced_disabled());
    assert!(target.is_cooldown_disabled(&combo));

    // Reset mode, force disabled via base_secs = 0
    target.cooldown_mode = None;
    target.cooldown_base_secs = Some(0);
    assert!(target.is_cooldown_forced_disabled());
    assert!(target.is_cooldown_disabled(&combo));

    // Inherits from combo when combo has CooldownMode::None
    target.cooldown_base_secs = None;
    combo.cooldown_mode = CooldownMode::None;
    assert!(combo.is_cooldown_disabled());
    assert!(!target.is_cooldown_forced_disabled());
    assert!(target.is_cooldown_disabled(&combo));
}

#[test]
fn test_target_execution_id() {
    let target_id = ComboTargetId(10);
    let account_id = AccountId::new(42);
    let target = ComboTarget {
        id: target_id,
        account_id: Some(account_id),
        ..ComboTarget::default()
    };

    let exec_id = TargetExecutionId::new(target_id, Some(account_id));
    assert_eq!(exec_id.target_id, target_id);
    assert_eq!(exec_id.account_id, Some(account_id));

    let exec_from_target = TargetExecutionId::from_target(&target);
    assert_eq!(exec_from_target, exec_id);

    let exec_from_target_ref: TargetExecutionId = (&target).into();
    assert_eq!(exec_from_target_ref, exec_id);

    let exec_from_id: TargetExecutionId = target_id.into();
    assert_eq!(exec_from_id.target_id, target_id);
    assert_eq!(exec_from_id.account_id, None);

    assert!(exec_id.matches_target(&target));
    assert!(exec_from_id.matches_target(&target));

    let other_target = ComboTarget {
        id: ComboTargetId(99),
        account_id: Some(account_id),
        ..ComboTarget::default()
    };
    assert!(!exec_id.matches_target(&other_target));

    let mism_account_target = ComboTarget {
        id: target_id,
        account_id: Some(AccountId::new(999)),
        ..ComboTarget::default()
    };
    assert!(!exec_id.matches_target(&mism_account_target));
}

#[test]
fn pricing_discount_validation_and_application() {
    use crate::{BillingSource, apply_pricing_discount, validate_pricing_discount_pct};
    use std::str::FromStr;

    assert_eq!(validate_pricing_discount_pct(0.0).unwrap(), 0.0);
    assert_eq!(validate_pricing_discount_pct(-0.0).unwrap(), 0.0);
    assert!(!validate_pricing_discount_pct(-0.0).unwrap().is_sign_negative());
    assert_eq!(validate_pricing_discount_pct(25.5).unwrap(), 25.5);
    assert_eq!(validate_pricing_discount_pct(99.99).unwrap(), 99.99);

    for bad in [-0.01, -10.0, 100.0, 120.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(validate_pricing_discount_pct(bad).is_err(), "expected error for {bad}");
    }

    assert!((apply_pricing_discount(10.0, 0.0) - 10.0).abs() < 1e-12);
    assert!((apply_pricing_discount(10.0, 20.0) - 8.0).abs() < 1e-12);
    assert!((apply_pricing_discount(3.0, 50.0) - 1.5).abs() < 1e-12);
    assert_eq!(apply_pricing_discount(0.0, 20.0), 0.0);
    assert_eq!(apply_pricing_discount(-5.0, 20.0), 0.0);

    for (src, expected) in [
        (BillingSource::Plan, "plan"),
        (BillingSource::Payg, "payg"),
        (BillingSource::PaygOverflow, "payg_overflow"),
    ] {
        assert_eq!(src.as_str(), expected);
        assert_eq!(BillingSource::from_db_str(expected), Some(src));
        assert_eq!(BillingSource::from_str(expected).unwrap(), src);
        let json = serde_json::to_string(&src).unwrap();
        assert_eq!(json, format!("\"{expected}\""));
        assert_eq!(serde_json::from_str::<BillingSource>(&json).unwrap(), src);
    }
    assert!(BillingSource::from_str("unknown").is_err());
}
