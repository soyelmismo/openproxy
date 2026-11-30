use super::*;
use serde_json::json;

fn schedule_body() -> serde_json::Value {
    use openproxy_types::pricing_schedule::{PeakClock, PeakWindow, PricingRate, PricingSchedule};
    serde_json::to_value(PricingSchedule {
        timezone: "UTC".to_string(),
        peak: PricingRate {
            input_per_1m: 6.0,
            output_per_1m: 24.0,
            cached_per_1m: Some(3.0),
        },
        off_peak: PricingRate {
            input_per_1m: 2.0,
            output_per_1m: 8.0,
            cached_per_1m: None,
        },
        peak_windows: vec![
            PeakWindow {
                days: vec![1, 2, 3, 4, 5],
                start: PeakClock::parse("01:00").expect("start"),
                end: PeakClock::parse("04:00").expect("end"),
            },
            PeakWindow {
                days: vec![1, 2, 3, 4, 5],
                start: PeakClock::parse("06:00").expect("start"),
                end: PeakClock::parse("10:00").expect("end"),
            },
        ],
        off_peak_dates: vec![
            openproxy_types::pricing_schedule::OffPeakDate::parse("2026-12-25").expect("date"),
        ],
    })
    .expect("serialize schedule")
}

/// PATCH is partial: the key must distinguish "leave the calendar alone"
/// from "remove it", or a client editing a cooldown would silently wipe the
/// combo's tariff (and a client clearing it would silently keep it).
#[test]
fn test_parse_pricing_schedule_partial_patch() {
    assert!(matches!(
        parse_pricing_schedule(&json!({ "name": "renamed" })).unwrap(),
        UpdateField::Ignore
    ));
    assert!(matches!(
        parse_pricing_schedule(&json!({ "pricing_schedule": null })).unwrap(),
        UpdateField::Reset
    ));
    let set = parse_pricing_schedule(&json!({ "pricing_schedule": schedule_body() }))
        .expect("valid schedule");
    let UpdateField::Set(schedule) = set else {
        panic!("an object must replace the calendar");
    };
    schedule
        .validate()
        .expect("round-tripped schedule is valid");
    assert_eq!(schedule.peak_windows.len(), 2);
    assert_eq!(schedule.peak.cached_per_1m, Some(3.0));
    assert_eq!(schedule.off_peak.cached_per_1m, None);
}

/// A calendar that cannot bill is rejected before the transaction opens:
/// non-UTC timezone, overlapping windows, a missing rate pair, unknown
/// fields, and a malformed date all have to fail loudly.
#[test]
fn test_parse_pricing_schedule_rejects_unbillable_calendars() {
    let mut bad_tz = schedule_body();
    bad_tz["timezone"] = json!("Europe/Madrid");
    assert!(parse_pricing_schedule(&json!({ "pricing_schedule": bad_tz })).is_err());

    let mut overlap = schedule_body();
    overlap["peak_windows"] = json!([
        { "days": [1], "start": "01:00", "end": "04:00" },
        { "days": [1], "start": "03:00", "end": "05:00" }
    ]);
    assert!(parse_pricing_schedule(&json!({ "pricing_schedule": overlap })).is_err());

    let mut no_windows = schedule_body();
    no_windows["peak_windows"] = json!([]);
    assert!(parse_pricing_schedule(&json!({ "pricing_schedule": no_windows })).is_err());

    let mut negative = schedule_body();
    negative["off_peak"]["input_per_1m"] = json!(-1.0);
    assert!(parse_pricing_schedule(&json!({ "pricing_schedule": negative })).is_err());

    let mut missing_pair = schedule_body();
    missing_pair["peak"]
        .as_object_mut()
        .expect("object")
        .remove("output_per_1m");
    assert!(parse_pricing_schedule(&json!({ "pricing_schedule": missing_pair })).is_err());

    let mut bad_date = schedule_body();
    bad_date["off_peak_dates"] = json!(["2026-02-30"]);
    assert!(parse_pricing_schedule(&json!({ "pricing_schedule": bad_date })).is_err());

    let mut unknown = schedule_body();
    unknown["surprise"] = json!(true);
    assert!(parse_pricing_schedule(&json!({ "pricing_schedule": unknown })).is_err());
}

/// PATCH semantics for the timeout object: absent preserves, `null` and
/// `{}` reset, and a non-empty object replaces the whole set (it never
/// merges phase-by-phase).
#[test]
fn test_parse_timeout_overrides_partial_patch() {
    assert!(matches!(
        parse_timeout_overrides(&json!({ "name": "renamed" })).unwrap(),
        UpdateField::Ignore
    ));
    assert!(matches!(
        parse_timeout_overrides(&json!({ "timeout_overrides": null })).unwrap(),
        UpdateField::Reset
    ));
    assert!(matches!(
        parse_timeout_overrides(&json!({ "timeout_overrides": {} })).unwrap(),
        UpdateField::Reset
    ));

    let set = parse_timeout_overrides(&json!({
        "timeout_overrides": { "ttft_ms": 10_000, "rotation_budget_ms": 45_000 }
    }))
    .expect("valid overrides");
    let UpdateField::Set(overrides) = set else {
        panic!("a non-empty object must replace the overrides");
    };
    assert_eq!(overrides.ttft_ms, Some(10_000));
    assert_eq!(overrides.rotation_budget_ms, Some(45_000));
    assert_eq!(overrides.connect_ms, None);
    assert_eq!(overrides.request_send_ms, None);
    assert_eq!(overrides.idle_chunk_ms, None);
    assert_eq!(overrides.total_ms, None);
}

/// Invalid phase values and unknown keys abort the PATCH before the
/// transaction opens, so the stored overrides stay untouched.
#[test]
fn test_parse_timeout_overrides_rejects_invalid_objects() {
    for bad in [
        json!({ "timeout_overrides": { "connect_ms": 0 } }),
        json!({ "timeout_overrides": { "connect_ms": 3_600_001 } }),
        json!({ "timeout_overrides": { "ttft_ms": "soon" } }),
        json!({ "timeout_overrides": { "surprise": 1 } }),
    ] {
        assert!(parse_timeout_overrides(&bad).is_err(), "must reject {bad}");
    }
}
