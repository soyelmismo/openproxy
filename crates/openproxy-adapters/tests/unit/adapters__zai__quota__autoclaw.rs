use super::*;

fn task_list(daily: Value) -> Value {
    serde_json::json!({ "data": [daily] })
}

#[test]
fn completed_daily_signin_is_detected() {
    let list = task_list(serde_json::json!({
        "task_id": "daily_signin",
        "status": "completed",
        "status_description": "已签到 3 天"
    }));
    let task = find_daily_signin(&list).expect("daily_signin entry");
    assert!(daily_signin_completed(task));
    assert_eq!(streak_of(task), 3);
}

#[test]
fn incomplete_daily_signin_is_not_completed() {
    let list = task_list(serde_json::json!({
        "task_id": "daily_signin",
        "status": "incomplete",
        "status_description": ""
    }));
    let task = find_daily_signin(&list).expect("daily_signin entry");
    assert!(!daily_signin_completed(task));
    assert_eq!(streak_of(task), 0);
}

#[test]
fn missing_daily_signin_entry_yields_none() {
    let list = task_list(serde_json::json!({ "task_id": "download_pc_app" }));
    assert!(find_daily_signin(&list).is_none());
}

#[test]
fn malformed_payload_yields_none_instead_of_panicking() {
    for bad in [
        serde_json::json!({}),
        serde_json::json!({"data": null}),
        serde_json::json!({"data": "not-an-array"}),
        serde_json::json!({"data": [{"task_id": 7}]}),
    ] {
        assert!(find_daily_signin(&bad).is_none(), "payload {bad}");
    }
}

#[test]
fn streak_parsing_takes_the_first_integer() {
    assert_eq!(parse_streak("已签到 12 天"), 12);
    assert_eq!(parse_streak("Checked in for 5 days"), 5);
    assert_eq!(parse_streak("no digits here"), 0);
    assert_eq!(parse_streak(""), 0);
}

#[test]
fn today_utc_is_an_iso_date() {
    let today = today_utc();
    assert_eq!(today.len(), 10);
    assert_eq!(&today[4..5], "-");
    assert_eq!(&today[7..8], "-");
}

#[test]
fn dedupe_window_blocks_a_second_run_but_allows_the_next_one() {
    let token = "Bearer test-credential";
    let start = 1_800_000_000_u64;
    assert!(checkin_dedupe_allows(token, start));
    assert!(!checkin_dedupe_allows(token, start + 30));
    assert!(!checkin_dedupe_allows(
        token,
        start + CHECKIN_DEDUPE_WINDOW_SECS - 1
    ));
    assert!(checkin_dedupe_allows(
        token,
        start + CHECKIN_DEDUPE_WINDOW_SECS
    ));
}

#[test]
fn dedupe_is_scoped_per_credential() {
    let start = 1_800_000_000_u64;
    assert!(checkin_dedupe_allows("Bearer account-a", start));
    assert!(checkin_dedupe_allows("Bearer account-b", start));
    assert!(!checkin_dedupe_allows("Bearer account-a", start + 1));
}
