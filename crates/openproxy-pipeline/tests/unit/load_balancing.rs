use super::*;
use openproxy_types::ids::{ComboId, ComboTargetId, ProviderId};

fn make_target(id: i64, priority: i32) -> ComboTarget {
    ComboTarget {
        id: ComboTargetId(id),
        combo_id: ComboId(1),
        provider_id: ProviderId::new(format!("p{id}")),
        account_id: None,
        model_row_id: None,
        sub_combo_id: None,
        priority_order: priority,
        weight: 1,
        active: true,
        cooldown_mode: None,
        cooldown_base_secs: None,
        cooldown_max_secs: None,
        cooldown_factor: None,
        rate_limit_scope: openproxy_types::providers::RateLimitScope::Account,
        thinking_effort: None,
        ..Default::default()
    }
}

fn make_combo(mode: PriorityMode) -> Combo {
    Combo {
        id: ComboId(1),
        name: "test-combo".into(),
        strategy: Strategy::Priority,
        priority_mode: mode,
        race_size: 1,
        created_at: "2024-01-01".into(),
        context_window: None,
        cooldown_mode: openproxy_types::config::CooldownMode::None,
        cooldown_base_secs: None,
        cooldown_max_secs: None,
        cooldown_factor: None,
        lkgp_exploration_rate: Some(0.0), // Disable exploration for deterministic exploitation tests
        selection_window_secs: Some(3600),
        preventive_rate_limit: false,
        ..Default::default()
    }
}

#[test]
fn test_lkgp_anchoring_and_failure_penalty() {
    let registry = SelectionRegistry::new();
    let combo = make_combo(PriorityMode::Lkgp);

    let t1 = make_target(1, 1);
    let t2 = make_target(2, 2);
    let t3 = make_target(3, 3);
    let targets = vec![t1, t2, t3];

    // No successes yet: strictly by priority_order.
    let res = resolve_lkgp(targets.clone(), &combo, &registry);
    assert_eq!(res[0].id.0, 1);
    assert_eq!(res[1].id.0, 2);
    assert_eq!(res[2].id.0, 3);

    // Target 2 succeeds and takes the head.
    registry.record_success(ComboTargetId(2));
    let res = resolve_lkgp(targets.clone(), &combo, &registry);
    assert_eq!(res[0].id.0, 2, "Target 2 should be at head after success");

    // A later success on Target 3 outranks the earlier one on Target 2.
    std::thread::sleep(std::time::Duration::from_millis(5));
    registry.record_success(ComboTargetId(3));
    let res = resolve_lkgp(targets.clone(), &combo, &registry);
    assert_eq!(
        res[0].id.0, 3,
        "Target 3 should be at head after latest success"
    );
    assert_eq!(res[1].id.0, 2);

    // A failure drops the known-good state, handing the head back.
    registry.record_failure(ComboTargetId(3));
    let res = resolve_lkgp(targets, &combo, &registry);
    assert_eq!(
        res[0].id.0, 2,
        "Target 2 should reclaim #1 after Target 3 fails"
    );
    assert_eq!(
        res[1].id.0, 1,
        "Target 1 (priority 1) beats failed Target 3 (priority 3)"
    );
    assert_eq!(res[2].id.0, 3);
}

#[test]
fn test_lkgp_untried_targets_beat_failed_favorites() {
    let registry = SelectionRegistry::new();
    let combo = make_combo(PriorityMode::Lkgp);

    let t1 = make_target(1, 10); // Favorite that failed
    let t2 = make_target(2, 20); // Untried target (e.g. fireworks)
    let t3 = make_target(3, 30); // Another favorite that failed

    registry.record_failure(ComboTargetId(1));
    registry.record_failure(ComboTargetId(3));

    let targets = vec![t1, t2, t3];
    let res = resolve_lkgp(targets, &combo, &registry);

    // An untried target beats the failing ones regardless of priority.
    assert_eq!(
        res[0].id.0, 2,
        "Untried target 2 must be tried before failed targets 1 and 3"
    );
    assert_eq!(
        res[1].id.0, 1,
        "Target 1 (priority 10) before Target 3 (priority 30)"
    );
    assert_eq!(res[2].id.0, 3);
}

#[test]
fn test_lkgp_exploration_picks_untried_targets() {
    let registry = SelectionRegistry::new();
    let mut combo = make_combo(PriorityMode::Lkgp);
    combo.lkgp_exploration_rate = Some(1.0); // 100% exploration

    let t1 = make_target(1, 1); // Tried
    let t2 = make_target(2, 2); // Untried
    let t3 = make_target(3, 3); // Tried

    registry.record_request(ComboTargetId(1));
    registry.record_request(ComboTargetId(3));

    let targets = vec![t1, t2, t3];
    let res = resolve_lkgp(targets, &combo, &registry);

    assert_eq!(
        res[0].id.0, 2,
        "100% exploration must rotate untried Target 2 to head"
    );
}

#[test]
fn test_load_balancing_shuffle() {
    let registry = SelectionRegistry::new();
    let mut combo = make_combo(PriorityMode::Strict);
    combo.strategy = Strategy::Shuffle;

    let targets = vec![make_target(1, 1), make_target(2, 2), make_target(3, 3)];
    let rr_counters = std::sync::Arc::new(dashmap::DashMap::new());

    let mut seen_orders = std::collections::HashSet::new();
    for _ in 0..100 {
        let res = execute_load_balancing(targets.clone(), &combo, &rr_counters, &registry);
        assert_eq!(res.len(), 3);
        let order: Vec<i64> = res.iter().map(|t| t.id.0).collect();
        seen_orders.insert(order);
    }

    // With 3 items and 100 trials, shuffle should generate multiple distinct permutations.
    assert!(
        seen_orders.len() > 1,
        "Strategy::Shuffle must produce distinct permutations across trials"
    );
}

#[test]
fn test_load_balancing_round_robin() {
    let registry = SelectionRegistry::new();
    let mut combo = make_combo(PriorityMode::Strict);
    combo.strategy = Strategy::RoundRobin;

    let targets = vec![make_target(1, 1), make_target(2, 2), make_target(3, 3)];
    let rr_counters = std::sync::Arc::new(dashmap::DashMap::new());

    let res1 = execute_load_balancing(targets.clone(), &combo, &rr_counters, &registry);
    assert_eq!(
        res1.iter().map(|t| t.id.0).collect::<Vec<_>>(),
        vec![1, 2, 3]
    );

    let res2 = execute_load_balancing(targets.clone(), &combo, &rr_counters, &registry);
    assert_eq!(
        res2.iter().map(|t| t.id.0).collect::<Vec<_>>(),
        vec![2, 3, 1]
    );

    let res3 = execute_load_balancing(targets.clone(), &combo, &rr_counters, &registry);
    assert_eq!(
        res3.iter().map(|t| t.id.0).collect::<Vec<_>>(),
        vec![3, 1, 2]
    );

    let res4 = execute_load_balancing(targets, &combo, &rr_counters, &registry);
    assert_eq!(
        res4.iter().map(|t| t.id.0).collect::<Vec<_>>(),
        vec![1, 2, 3]
    );
}

#[test]
fn test_lkgp_and_least_used_do_not_panic_under_concurrent_registry_updates() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    let registry = Arc::new(SelectionRegistry::new());
    let combo = make_combo(PriorityMode::Lkgp);
    let targets: Vec<ComboTarget> = (1..=32).map(|i| make_target(i, i as i32)).collect();
    let stop = Arc::new(AtomicBool::new(false));

    let reg_writer = Arc::clone(&registry);
    let stop_writer = Arc::clone(&stop);
    let writer = std::thread::spawn(move || {
        let mut n = 0u64;
        while !stop_writer.load(Ordering::Relaxed) {
            let id = ComboTargetId(((n % 32) + 1) as i64);
            reg_writer.record_request(id);
            if n.is_multiple_of(2) {
                reg_writer.record_success(id);
            } else {
                reg_writer.record_failure(id);
            }
            n = n.wrapping_add(1);
        }
    });

    for _ in 0..200 {
        let lkgp = resolve_lkgp(targets.clone(), &combo, &registry);
        assert_eq!(lkgp.len(), 32);
        let lu = resolve_least_used(targets.clone(), 3600, &registry);
        assert_eq!(lu.len(), 32);
    }

    stop.store(true, Ordering::Relaxed);
    writer.join().expect("writer thread joined");
}

#[test]
fn test_reserve_targets_stay_at_tail_in_lkgp_and_exploration() {
    let registry = SelectionRegistry::new();
    let mut combo = make_combo(PriorityMode::Lkgp);
    combo.lkgp_exploration_rate = Some(1.0); // 100% exploration

    let p1 = make_target(1, 1);
    let p2 = make_target(2, 2);
    let mut r1 = make_target(3, 3);
    r1.reserve = true;
    let mut r2 = make_target(4, 0); // even with lower priority_order, reserve stays at tail
    r2.reserve = true;

    // Even if reserve targets succeeded most recently, they must never be promoted.
    registry.record_success(ComboTargetId(3));
    registry.record_success(ComboTargetId(4));
    registry.record_request(ComboTargetId(1));
    registry.record_request(ComboTargetId(2));

    let targets = vec![p1, p2, r1, r2];
    let rr_counters = std::sync::Arc::new(dashmap::DashMap::new());

    for _ in 0..50 {
        let res = execute_load_balancing(targets.clone(), &combo, &rr_counters, &registry);
        assert_eq!(res.len(), 4);
        assert!(
            !res[0].reserve && !res[1].reserve,
            "primaries must stay ahead of reserves"
        );
        assert_eq!(
            res[2].id.0, 4,
            "reserve r2 (priority 0) precedes r1 (priority 3)"
        );
        assert_eq!(res[3].id.0, 3);
    }

    // With exploration disabled, primary with latest success wins, reserves stay at tail.
    combo.lkgp_exploration_rate = Some(0.0);
    registry.record_success(ComboTargetId(2));
    let res = execute_load_balancing(targets, &combo, &rr_counters, &registry);
    assert_eq!(
        res.iter().map(|t| t.id.0).collect::<Vec<_>>(),
        vec![2, 1, 4, 3]
    );
}

#[test]
fn test_reserve_targets_stay_at_tail_across_all_strategies_and_all_reserve() {
    let registry = SelectionRegistry::new();
    let rr_counters = std::sync::Arc::new(dashmap::DashMap::new());

    let p1 = make_target(1, 10);
    let p2 = make_target(2, 20);
    let mut r1 = make_target(3, 2);
    r1.reserve = true;
    let mut r2 = make_target(4, 1);
    r2.reserve = true;
    let targets = vec![p1, p2, r1.clone(), r2.clone()];

    // RoundRobin, Shuffle, Weighted, LeastUsed, P2c must all keep r2(id=4), r1(id=3) at the tail
    for (strategy, mode) in [
        (Strategy::RoundRobin, PriorityMode::Strict),
        (Strategy::Shuffle, PriorityMode::Strict),
        (Strategy::Priority, PriorityMode::Weighted),
        (Strategy::Priority, PriorityMode::LeastUsed),
        (Strategy::Priority, PriorityMode::P2c),
    ] {
        let mut combo = make_combo(mode);
        combo.strategy = strategy;
        for _ in 0..10 {
            let res = execute_load_balancing(targets.clone(), &combo, &rr_counters, &registry);
            assert_eq!(res.len(), 4);
            assert!(!res[0].reserve && !res[1].reserve);
            assert_eq!(res[2].id.0, 4);
            assert_eq!(res[3].id.0, 3);
        }
    }

    // When all targets are reserve, they stay sorted by (priority_order, id)
    let combo = make_combo(PriorityMode::Lkgp);
    let res_only = execute_load_balancing(vec![r1, r2], &combo, &rr_counters, &registry);
    assert_eq!(
        res_only.iter().map(|t| t.id.0).collect::<Vec<_>>(),
        vec![4, 3]
    );
}
