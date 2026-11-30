use super::*;
use std::time::Duration;

#[test]
fn test_new_and_basic_metrics() {
    let registry = SelectionRegistry::new();
    let t = ComboTargetId(999);
    assert_eq!(registry.last_success_within(t, 10), 0);
    assert_eq!(registry.request_count_within(t, 10), 0);
    registry.record_request(t);
    assert_eq!(registry.last_success_within(t, 10), 0);
    assert_eq!(registry.request_count_within(t, 10), 1);

    let registry = SelectionRegistry::new();
    assert!(registry.is_empty());
    assert_eq!(registry.len(), 0);

    let target_1 = ComboTargetId(1);

    registry.record_request(target_1);
    assert!(!registry.is_empty());
    assert_eq!(registry.len(), 1);

    assert_eq!(registry.last_success_within(target_1, 10), 0);
    assert_eq!(registry.request_count_within(target_1, 10), 1);

    registry.record_success(target_1);
    assert_eq!(registry.len(), 1);

    let last_success = registry.last_success_within(target_1, 10);
    assert!(last_success > 0);
    assert_eq!(registry.request_count_within(target_1, 10), 2);
}

#[test]
fn test_record_success_new_target() {
    let registry = SelectionRegistry::new();
    let target = ComboTargetId(42);

    registry.record_success(target);
    assert_eq!(registry.len(), 1);
    assert_eq!(registry.request_count_within(target, 10), 1);
    assert!(registry.last_success_within(target, 10) > 0);
}

#[test]
fn test_record_failure_clears_last_success() {
    let registry = SelectionRegistry::new();
    let target = ComboTargetId(42);

    registry.record_success(target);
    assert!(registry.last_success_within(target, 10) > 0);

    registry.record_failure(target);
    assert_eq!(registry.last_success_within(target, 10), 0);
    assert_eq!(registry.request_count_within(target, 10), 2);
}

#[test]
fn test_time_windows() {
    let registry = SelectionRegistry::new();
    let target_1 = ComboTargetId(1);

    registry.record_success(target_1);

    std::thread::sleep(Duration::from_millis(10));

    assert!(registry.last_success_within(target_1, 10) > 0);
    assert_eq!(registry.request_count_within(target_1, 10), 1);

    assert_eq!(registry.last_success_within(target_1, 0), 0);
    assert_eq!(registry.request_count_within(target_1, 0), 0);
}

#[test]
fn test_prune_stale() {
    let registry = SelectionRegistry::new();
    let target_1 = ComboTargetId(1);
    let target_2 = ComboTargetId(2);

    registry.record_success(target_1);
    registry.record_request(target_2);

    std::thread::sleep(Duration::from_millis(10));

    assert_eq!(registry.prune_stale(Duration::from_secs(10)), 0);
    assert_eq!(registry.len(), 2);

    let removed = registry.prune_stale(Duration::from_millis(0));
    assert_eq!(removed, 2);
    assert_eq!(registry.len(), 0);
}

#[test]
fn test_last_activity_within() {
    let registry = SelectionRegistry::new();
    let target_1 = ComboTargetId(1);
    let target_2 = ComboTargetId(2);

    assert_eq!(registry.last_activity_within(target_1, 10), 0);

    registry.record_request(target_1);
    let act1 = registry.last_activity_within(target_1, 10);
    assert!(act1 > 0);

    registry.record_failure(target_2);
    let act2 = registry.last_activity_within(target_2, 10);
    assert!(act2 > 0);

    std::thread::sleep(Duration::from_millis(10));
    assert_eq!(registry.last_activity_within(target_1, 0), 0);
}

#[test]
fn test_reputation_score_and_penalties() {
    let registry = SelectionRegistry::new();
    let healthy = ComboTargetId(10);
    let failing = ComboTargetId(20);
    let timeout = ComboTargetId(30);
    let untried = ComboTargetId(40);

    assert_eq!(registry.reputation_score(untried, 60), 1.0);

    for _ in 0..10 {
        registry.record_success_with_latency(healthy, 200);
    }
    let score_healthy = registry.reputation_score(healthy, 60);
    assert!((score_healthy - 1.0).abs() < 1e-4);

    for _ in 0..2 {
        registry.record_success_with_latency(failing, 300);
    }
    for _ in 0..8 {
        registry.record_failure_with_kind(failing, false);
    }
    let score_failing = registry.reputation_score(failing, 60);
    assert!(score_failing < 0.25);
    assert!(score_failing >= 0.05);

    for _ in 0..5 {
        registry.record_success_with_latency(timeout, 500);
    }
    for _ in 0..5 {
        registry.record_failure_with_kind(timeout, true);
    }
    let score_timeout = registry.reputation_score(timeout, 60);
    assert!(score_timeout < score_healthy);
    assert!(score_timeout < 0.35);

    let metrics = registry.target_metrics(timeout);
    assert_eq!(metrics.success_count, 5);
    assert_eq!(metrics.failure_count, 5);
    assert_eq!(metrics.timeout_count, 5);
}

#[test]
fn test_update_entry_invocation_and_len() {
    let registry = SelectionRegistry::new();
    let target = ComboTargetId(101);
    let mut calls = 0;

    registry.update_entry(target, |_| {
        calls += 1;
    });
    assert_eq!(calls, 1);
    assert_eq!(registry.len(), 1);

    registry.update_entry(target, |_| {
        calls += 1;
    });
    assert_eq!(calls, 2);
    assert_eq!(registry.len(), 1);
}

#[test]
fn test_reader_concurrency_fastpath() {
    let registry = std::sync::Arc::new(SelectionRegistry::new());
    let target = ComboTargetId(202);
    registry.record_request(target);

    let (tx, rx) = std::sync::mpsc::channel();
    let reg_clone = std::sync::Arc::clone(&registry);

    let read_guard = registry.inner.read().unwrap_or_else(|e| e.into_inner());

    let handle = std::thread::spawn(move || {
        reg_clone.record_success(target);
        let _ = tx.send(());
    });

    let recv_res = rx.recv_timeout(Duration::from_secs(2));
    drop(read_guard);
    let join_res = handle.join();

    assert!(
        recv_res.is_ok(),
        "Fastpath update should not block on existing read guard"
    );
    assert!(join_res.is_ok());
    assert_eq!(registry.target_metrics(target).success_count, 1);
}

#[test]
fn test_concurrent_lazy_init_same_id() {
    let registry = std::sync::Arc::new(SelectionRegistry::new());
    let target = ComboTargetId(303);
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
    let mut handles = Vec::new();

    for _ in 0..4 {
        let reg = std::sync::Arc::clone(&registry);
        let bar = std::sync::Arc::clone(&barrier);
        handles.push(std::thread::spawn(move || {
            bar.wait();
            for _ in 0..100 {
                reg.record_success(target);
            }
        }));
    }

    for h in handles {
        h.join().expect("worker thread should not panic");
    }

    let metrics = registry.target_metrics(target);
    assert_eq!(metrics.success_count, 400);
    assert_eq!(metrics.failure_count, 0);
    assert_eq!(registry.len(), 1);
}

#[test]
fn test_poison_recovery_write_panic() {
    let registry = std::sync::Arc::new(SelectionRegistry::new());
    let reg_clone = std::sync::Arc::clone(&registry);

    let _ = std::thread::spawn(move || {
        let _guard = reg_clone.inner.write().unwrap();
        panic!("intentional panic while holding write lock");
    })
    .join();

    assert!(registry.inner.is_poisoned());

    let target = ComboTargetId(404);
    registry.record_request(target);
    registry.record_success(target);
    registry.record_failure(target);

    assert_eq!(registry.len(), 1);
    let metrics = registry.target_metrics(target);
    assert_eq!(metrics.success_count, 1);
    assert_eq!(metrics.failure_count, 1);
}

#[test]
fn test_saturated_request_count_vs_success_wrap() {
    let registry = SelectionRegistry::new();
    let target = ComboTargetId(505);

    registry.record_request(target);
    {
        let g = registry.inner.write().unwrap_or_else(|e| e.into_inner());
        let entry = g.get(&target.0).expect("entry must exist");
        entry.request_count.store(u64::MAX, Ordering::Relaxed);
    }

    registry.record_request(target);
    {
        let g = registry.inner.read().unwrap_or_else(|e| e.into_inner());
        let entry = g.get(&target.0).expect("entry must exist");
        assert_eq!(entry.request_count.load(Ordering::Relaxed), u64::MAX);
    }

    registry.record_success(target);
    {
        let g = registry.inner.read().unwrap_or_else(|e| e.into_inner());
        let entry = g.get(&target.0).expect("entry must exist");
        assert_eq!(entry.request_count.load(Ordering::Relaxed), 0);
    }
}
