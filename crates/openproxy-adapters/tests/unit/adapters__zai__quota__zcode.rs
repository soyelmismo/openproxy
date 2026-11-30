use super::*;
use serde_json::json;
fn balance() -> Value {
    json!({"code":0,"data":{"plans":[{"user_plan_id":"plan-user","plan_id":"starter","name":"Weekend Build",
        "status":"active","starts_at":500,"ends_at":2000,"entitlements":[{"entitlement_id":"ent","effective_at":800,
        "capabilities":["model:glm-5.3-flash"]}]}],"balances":[{"bucket_id":"bucket","user_plan_id":"plan-user",
        "plan_id":"starter","entitlement_id":"ent","unit_type":"token","capabilities":["model:glm-5.3-flash"],
        "total_units":300000000,"used_units":25718,"remaining_units":299974282,"available_units":299974282,
        "period_start":500,"period_end":2000,"expires_at":2000}]}})
}
#[test]
fn genuine_starter_balance_preserves_exact_tokens_and_capabilities() {
    let pools = parse_zcode_pools(&balance(), 1000).unwrap();
    let p = &pools[0];
    assert_eq!(p.remaining, Some(299974282));
    assert_eq!(p.used, Some(25718));
    assert_eq!(p.plan_name.as_deref(), Some("Weekend Build"));
    assert!(p.is_usable_for_model(1000, "GLM-5.3-Flash"));
    assert!(!p.is_usable_for_model(1000, "glm-5.3"));
    assert!(!p.is_usable_for_model(700, "glm-5.3-flash"));
    assert_eq!(
        parse_zcode_pools(&balance(), 2000).unwrap()[0].status,
        QuotaPoolStatus::Expired
    );
}
#[test]
fn absent_requires_both_complete_empty_lists() {
    assert_eq!(
        parse_zcode_pools(&json!({"data":{"plans":[],"balances":[]}}), 1000).unwrap()[0].status,
        QuotaPoolStatus::Absent
    );
    for v in [
        json!({"data":{"plans":[]}}),
        json!({"success":false,"data":{"plans":[],"balances":[]}}),
        json!({}),
    ] {
        assert!(parse_zcode_pools(&v, 1000).is_err());
    }
}
#[test]
fn malformed_unknown_and_inconsistent_data_fail_closed() {
    for (key, value) in [
        ("capabilities", json!([])),
        ("used_units", json!(-1)),
        ("expires_at", json!("tomorrow")),
        ("user_plan_id", json!("other")),
        ("remaining_units", json!(300000001)),
    ] {
        let mut v = balance();
        v["data"]["balances"][0][key] = value;
        assert!(parse_zcode_pools(&v, 1000).is_err(), "{key}");
    }
}
#[test]
fn exhausted_reserved_and_numeric_strings_are_explicit() {
    let mut v = balance();
    v["data"]["balances"][0]["available_units"] = json!(0);
    assert_eq!(
        parse_zcode_pools(&v, 1000).unwrap()[0].status,
        QuotaPoolStatus::Exhausted
    );
    v["data"]["balances"][0]["available_units"] = json!("299974282");
    assert!(parse_zcode_pools(&v, 1000).unwrap()[0].is_usable_for_model(1000, "glm-5.3-flash"));
}
