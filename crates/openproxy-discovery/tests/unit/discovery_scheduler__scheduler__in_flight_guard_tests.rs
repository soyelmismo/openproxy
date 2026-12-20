use super::*;

#[test]
fn in_flight_guard_cleans_up_on_drop_and_panic() {
    let in_flight = Arc::new(parking_lot::Mutex::new(HashSet::new()));
    let pid = ProviderId::new("test-provider");
    in_flight.lock().insert(pid.clone());

    {
        let _guard = InFlightGuard {
            in_flight: Arc::clone(&in_flight),
            provider: pid.clone(),
        };
        assert!(in_flight.lock().contains(&pid));
    }
    assert!(
        !in_flight.lock().contains(&pid),
        "guard must remove provider on normal drop"
    );

    in_flight.lock().insert(pid.clone());
    let set_for_panic = Arc::clone(&in_flight);
    let pid_for_panic = pid.clone();
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _guard = InFlightGuard {
            in_flight: set_for_panic,
            provider: pid_for_panic,
        };
        panic!("simulated discovery tick panic");
    }));
    assert!(res.is_err());
    assert!(
        !in_flight.lock().contains(&pid),
        "guard must remove provider on panic unwind"
    );
}

#[test]
fn compute_sleep_duration_avoids_busy_loop_when_due_item_is_in_flight() {
    let now = tokio::time::Instant::now();
    let p_due = ProviderId::new("provider-due-in-flight");
    let p_later = ProviderId::new("provider-later");

    let mut in_flight = HashSet::new();
    in_flight.insert(p_due.clone());

    // Only item is due and in-flight -> must sleep >= IN_FLIGHT_DUE_POLL_FLOOR (never Duration::ZERO)
    let dur_only_in_flight = compute_coordinator_sleep_duration(
        vec![(&p_due, now)],
        &in_flight,
        now,
        Duration::from_secs(10),
    );
    assert_eq!(dur_only_in_flight, IN_FLIGHT_DUE_POLL_FLOOR);

    // Due in-flight item + future idle item -> sleeps until the future idle item (capped by db_check_interval)
    let dur_with_idle = compute_coordinator_sleep_duration(
        vec![(&p_due, now), (&p_later, now + Duration::from_secs(5))],
        &in_flight,
        now,
        Duration::from_secs(10),
    );
    assert_eq!(dur_with_idle, Duration::from_secs(5));
}
