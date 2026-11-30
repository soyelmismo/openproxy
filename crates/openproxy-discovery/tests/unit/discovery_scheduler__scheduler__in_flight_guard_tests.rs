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
