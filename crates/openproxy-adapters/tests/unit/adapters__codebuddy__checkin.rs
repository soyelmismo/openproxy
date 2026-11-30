use super::*;

#[test]
fn test_build_codebuddy_checkin_request_headers() {
    let req = build_codebuddy_checkin_request(
        CODEBUDDY_DAILY_CHECKIN_URL,
        "test_token_123",
        Some("http://proxy.local:8080"),
    );

    assert_eq!(req.proxy.as_deref(), Some("http://proxy.local:8080"));
    assert_eq!(
        req.headers.get("authorization").and_then(|h| h.to_str().ok()),
        Some("Bearer test_token_123")
    );
    assert_eq!(
        req.headers.get("content-type").and_then(|h| h.to_str().ok()),
        Some("application/json")
    );
    assert_eq!(
        req.headers.get("x-domain").and_then(|h| h.to_str().ok()),
        Some("copilot.tencent.com")
    );
    assert_eq!(
        req.headers.get("x-product").and_then(|h| h.to_str().ok()),
        Some("codebuddy")
    );
    assert_eq!(
        req.headers.get("x-product-code").and_then(|h| h.to_str().ok()),
        Some("codebuddy")
    );
    assert_eq!(req.body.as_deref(), Some(&b"{}"[..]));
}

#[test]
fn test_parse_codebuddy_claim_response_success() {
    let json = serde_json::json!({
        "code": 0,
        "msg": "success",
        "data": {
            "credits": 100
        }
    });
    let res = parse_codebuddy_claim_response(200, &json);
    assert!(res.success);
    assert!(res.newly_claimed);
    assert_eq!(res.credits_granted, Some(100));
    assert_eq!(res.raw_code, 0);
    assert_eq!(res.status, CodeBuddyCheckinStatus::CanCheckIn);
}

#[test]
fn test_parse_codebuddy_claim_response_already_claimed_idempotent() {
    // HTTP 400 with code 10001
    let json = serde_json::json!({
        "code": 10001,
        "msg": "今天已签到"
    });
    let res = parse_codebuddy_claim_response(400, &json);
    assert!(res.success, "already checked in must be treated as idempotent success");
    assert!(!res.newly_claimed);
    assert_eq!(res.credits_granted, None);
    assert_eq!(res.raw_code, 10001);
    assert_eq!(res.status, CodeBuddyCheckinStatus::AlreadyCheckedIn);
}

#[test]
fn test_parse_codebuddy_claim_response_activity_inactive() {
    let json = serde_json::json!({
        "code": 1003,
        "msg": "活动已结束"
    });
    let res = parse_codebuddy_claim_response(200, &json);
    assert!(!res.success);
    assert!(!res.newly_claimed);
    assert_eq!(res.raw_code, 1003);
    assert_eq!(res.status, CodeBuddyCheckinStatus::ActivityInactive);
}

#[test]
fn test_parse_codebuddy_status_response_scenarios() {
    let pending_json = serde_json::json!({
        "code": 0,
        "data": {
            "has_checked_in": false
        }
    });
    let pending = parse_codebuddy_status_response(200, &pending_json);
    assert_eq!(pending.status, CodeBuddyCheckinStatus::CanCheckIn);
    assert!(!pending.has_checked_in);
    assert!(pending.activity_active);

    let checked_json = serde_json::json!({
        "code": 0,
        "data": {
            "has_checked_in": true
        }
    });
    let checked = parse_codebuddy_status_response(200, &checked_json);
    assert_eq!(checked.status, CodeBuddyCheckinStatus::AlreadyCheckedIn);
    assert!(checked.has_checked_in);

    let inactive_json = serde_json::json!({
        "code": 1003,
        "msg": "activity ended"
    });
    let inactive = parse_codebuddy_status_response(200, &inactive_json);
    assert_eq!(inactive.status, CodeBuddyCheckinStatus::ActivityInactive);
    assert!(!inactive.activity_active);
}

#[test]
fn test_calculate_codebuddy_streak() {
    let today = chrono::NaiveDate::from_ymd_opt(2026, 10, 9).unwrap();

    // 1. New or empty streak: returns 1
    assert_eq!(calculate_codebuddy_streak(None, None, today), 1);
    assert_eq!(calculate_codebuddy_streak(Some(""), Some(0), today), 1);
    assert_eq!(calculate_codebuddy_streak(Some("invalid"), Some(5), today), 1);

    // 2. Last checkin yesterday: streak + 1
    assert_eq!(
        calculate_codebuddy_streak(Some("2026-10-08"), Some(3), today),
        4
    );
    assert_eq!(
        calculate_codebuddy_streak(Some("2026-10-08"), None, today),
        1
    );

    // 3. Last checkin today: keep existing streak
    assert_eq!(
        calculate_codebuddy_streak(Some("2026-10-09"), Some(4), today),
        4
    );
    assert_eq!(
        calculate_codebuddy_streak(Some("2026-10-09"), Some(0), today),
        1
    );

    // 4. Discontinuous: older than yesterday resets to 1
    assert_eq!(
        calculate_codebuddy_streak(Some("2026-10-07"), Some(10), today),
        1
    );

    // 5. Future date resets to 1
    assert_eq!(
        calculate_codebuddy_streak(Some("2026-10-10"), Some(5), today),
        1
    );
}
