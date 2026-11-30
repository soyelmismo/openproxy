use super::*;
use serde_json::json;

const NOW: u64 = 1_727_000_000;

/// Subscription and limits bodies shaped exactly as the two upstreams send
/// them: `productName`/`periodEndTime` in millis, and a `data.limits`
/// array carrying the session, weekly and monthly windows at once.
fn bodies() -> (Value, Value) {
    let subscription = json!({
        "code": 200, "msg": "Operation successful", "success": true,
        "data": [{
            "id": 8888, "productId": "coding-plan-pro",
            "productName": "Z.ai Coding Plan Pro", "status": "VALID",
            "inCurrentPeriod": true,
            "periodStartTime": 1726000000000_u64, "periodEndTime": 1728600000000_u64
        }]
    });
    let limits = json!({
        "code": 0, "success": true,
        "data": {
            "level": "Pro",
            "limits": [
                { "type": "TIME_LIMIT", "number": 100000000, "usage": 250000,
                  "remaining": 99750000, "percentage": 0.25,
                  "nextResetTime": 1728600000000_u64,
                  "usageDetails": [
                      { "modelCode": "GLM-5.3", "usage": 150000 },
                      { "modelCode": "GLM-5.3-Flash", "usage": 100000 }
                  ] },
                { "type": "WEEKLY", "number": 500, "usage": 300,
                  "remaining": 200, "nextResetTime": 1729000000000_u64 },
                { "type": "MONTHLY", "number": 2000, "usage": 1800,
                  "remaining": 200, "nextResetTime": 1730000000000_u64 }
            ]
        }
    });
    (subscription, limits)
}

#[test]
fn one_paid_pool_reports_the_minimum_of_every_window() {
    let (subscription, limits) = bodies();
    let pools = parse_coding_plan_pools(&subscription, &limits, NOW).unwrap();
    assert_eq!(pools.len(), 1);

    let pool = &pools[0];
    assert_eq!(pool.source, QuotaSource::CodingPlan);
    assert_eq!(pool.plan_name.as_deref(), Some("Z.ai Coding Plan Pro"));
    assert_eq!(pool.unit, "percentage");
    assert_eq!(pool.limit, Some(100));
    // Session 99.75%, weekly 40%, monthly 10% -> the monthly window binds.
    assert_eq!(pool.remaining, Some(10));
    assert_eq!(pool.used, Some(90));
    assert_eq!(pool.status, QuotaPoolStatus::Active);
    assert_eq!(pool.reset_at.as_deref(), Some("1730000000"));
    assert_eq!(pool.expires_at.as_deref(), Some("1728600000"));
    assert_eq!(pool.fetch_error, None);
    assert_eq!(pool.last_fetched_at, NOW.to_string());

    // Account-wide: no model list authorizes every catalog model.
    assert!(pool.model_ids.is_empty());
    assert!(pool.is_usable_for_model(NOW, "glm-5.3"));
    assert!(pool.is_usable_for_model(NOW, "glm-5.3-flash"));

    // Per-model detail is preserved from the legacy decomposition.
    let details = pool.model_details.as_deref().expect("details present");
    assert_eq!(details.len(), 2);
    assert_eq!(details[0].model_id, "GLM-5.3");
    assert_eq!(details[0].session_used, 150000);
    assert_eq!(details[1].model_id, "GLM-5.3-Flash");
}

#[test]
fn a_spent_weekly_or_monthly_window_exhausts_the_whole_plan() {
    for spent in ["WEEKLY", "MONTHLY"] {
        let (subscription, mut limits) = bodies();
        let array = limits["data"]["limits"].as_array_mut().unwrap();
        let window = array
            .iter_mut()
            .find(|w| w["type"] == spent)
            .expect("window present");
        window["usage"] = json!(window["number"].as_i64().unwrap());
        window["remaining"] = json!(0);

        let pools = parse_coding_plan_pools(&subscription, &limits, NOW).unwrap();
        assert_eq!(pools[0].remaining, Some(0), "{spent} window binds");
        assert_eq!(pools[0].status, QuotaPoolStatus::Exhausted);
        assert!(!pools[0].is_usable_for_model(NOW, "glm-5.3"));
        // The untouched session window must not be mistaken for headroom.
        assert!(pools[0].reports_exhaustion_for_model(NOW, "glm-5.3"));
    }
}

#[test]
fn an_active_plan_past_its_period_is_expired_not_exhausted() {
    let (subscription, limits) = bodies();
    let pools = parse_coding_plan_pools(&subscription, &limits, 1_728_600_000).unwrap();
    assert_eq!(pools[0].status, QuotaPoolStatus::Expired);
    assert_eq!(pools[0].remaining, Some(10));
}

#[test]
fn confirmed_absence_survives_a_limits_body_that_reports_no_plan() {
    let subscription = json!({"code":200,"msg":"Operation successful","data":[],"success":true});
    // With no plan to meter the limits endpoint answers "no coding plan".
    let limits = json!({"code":500,"success":false,"data":null,"msg":"no coding plan"});
    let pools = parse_coding_plan_pools(&subscription, &limits, NOW).unwrap();
    assert_eq!(pools.len(), 1);
    assert_eq!(pools[0].status, QuotaPoolStatus::Absent);
    assert_eq!(pools[0].remaining, None);
    assert_eq!(pools[0].fetch_error, None);
}

#[test]
fn absence_is_only_ever_claimed_from_a_readable_subscription_list() {
    // Expired/inactive entries are still an affirmative "no active plan".
    let lapsed = json!({"code":200,"success":true,"data":[
        {"productName":"Z.ai Coding Plan Pro","status":"EXPIRED","inCurrentPeriod":true}]});
    assert_eq!(
        parse_coding_plan_pools(&lapsed, &bodies().1, NOW).unwrap()[0].status,
        QuotaPoolStatus::Absent
    );

    // A failed subscription envelope, or one with no list at all, proves
    // nothing about the plan and must fail closed instead.
    for subscription in [
        json!({"code":401,"success":false,"msg":"unauthorized"}),
        json!({"code":500,"success":false}),
        json!({"code":200,"success":true}),
        json!({"code":200,"success":true,"data":[{}]}),
        json!({"code":200,"success":true,"data":[{"status":"UNKNOWN"}]}),
        json!({"code":200,"success":true,"data":[{"status":"VALID","inCurrentPeriod":"bad"}]}),
        json!([]),
    ] {
        assert!(
            parse_coding_plan_pools(&subscription, &bodies().1, NOW).is_err(),
            "{subscription} must not read as absent"
        );
    }
}

#[test]
fn an_active_plan_with_unreadable_windows_is_never_unlimited() {
    let (subscription, _) = bodies();
    for data in [
        json!({"level":"Pro"}),
        json!({"level":"Pro","limits":[]}),
        json!({"level":"Pro","limits":[{"type":"WEEKLY"}]}),
        json!({"level":"Pro","limits":[{"type":"WEEKLY","number":0,"usage":0}]}),
        json!({"level":"Pro","limits":[{"type":"WEEKLY","number":500,"usage":"soon"}]}),
    ] {
        let limits = json!({"code":0,"success":true,"data":data});
        assert!(
            parse_coding_plan_pools(&subscription, &limits, NOW).is_err(),
            "{data} must not invent a full budget"
        );
    }
}

#[test]
fn a_failed_limits_envelope_is_unreadable_rather_than_absent() {
    let (subscription, _) = bodies();
    for limits in [
        json!({"code":500,"success":false,"msg":"internal error"}),
        json!({"code":401,"success":false}),
        json!([]),
        json!({"code":200,"success":true,"data":[]}),
    ] {
        assert!(
            parse_coding_plan_pools(&subscription, &limits, NOW).is_err(),
            "{limits} must not read as absent"
        );
    }
}

#[test]
fn official_percentage_is_used_percent_not_remaining_or_a_fraction() {
    for (used, remaining) in [(0.0, 100), (0.25, 99), (1.0, 99), (80.0, 20), (100.0, 0)] {
        assert_eq!(
            remaining_percent(&json!({"percentage":used})),
            Some(remaining)
        );
    }
    assert_eq!(
        remaining_percent(&json!({"percentage":0,"number":100,"usage":100,"remaining":0})),
        Some(0)
    );
    for value in [
        json!({"percentage":-1}),
        json!({"percentage":101}),
        json!({"percentage":"invalid"}),
        json!({"number":100,"usage":-1}),
    ] {
        assert_eq!(remaining_percent(&value), None);
    }
}

#[test]
fn token_counters_and_percentages_agree_on_the_same_window() {
    let (subscription, mut limits) = bodies();
    limits["data"]["limits"][1]["percentage"] = json!(60);
    let pools = parse_coding_plan_pools(&subscription, &limits, NOW).unwrap();
    assert_eq!(pools[0].remaining, Some(10));

    // A smaller explicit remaining counter is conservative, even if the
    // snapshot contains contradictory redundant usage counters.
    limits["data"]["limits"][2]["remaining"] = json!(180);
    assert_eq!(
        parse_coding_plan_pools(&subscription, &limits, NOW).unwrap()[0].remaining,
        Some(9)
    );
}
