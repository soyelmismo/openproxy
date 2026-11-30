use super::*;
use std::sync::atomic::AtomicU64;

fn make_guard(input_units: i64, output_per_1m: f64, max_units: i64) -> CreditStreamGuard {
    let conn = match rusqlite::Connection::open_in_memory() {
        Ok(c) => Arc::new(parking_lot::Mutex::new(c)),
        Err(e) => panic!("open_in_memory failed: {e}"),
    };
    CreditStreamGuard {
        conn,
        api_key_id: 1,
        request_id: "req-wave3".to_string(),
        attempt: 1,
        input_units,
        output_per_1m,
        max_units,
        delivered_bytes: AtomicU64::new(0),
        checkpointed_bytes: AtomicU64::new(0),
    }
}

#[test]
fn checkpoint_units_scales_in_micro_usdc_not_undercharged_by_1m() {
    // $10 / 1M tokens -> 10 micro-USDC per token/byte. 1000 bytes -> 10_000 units (+1 rounding).
    let guard = make_guard(500, 10.0, 1_000_000);
    assert_eq!(guard.checkpoint_units(0), 0);
    assert_eq!(guard.checkpoint_units(1_000), 10_501);
}

#[test]
fn checkpoint_units_guards_nan_negative_and_infinity() {
    let nan_guard = make_guard(100, f64::NAN, 10_000);
    assert_eq!(nan_guard.checkpoint_units(50), 101);

    let neg_guard = make_guard(100, -50.0, 10_000);
    assert_eq!(neg_guard.checkpoint_units(50), 101);

    let inf_guard = make_guard(100, f64::INFINITY, 10_000);
    assert_eq!(inf_guard.checkpoint_units(50), 10_000);
}
