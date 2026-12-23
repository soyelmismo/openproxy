use super::*;
use serde_json::json;

#[test]
fn test_parse_nullable_str() {
    let obj = json!({ "valid": "text", "empty": null, "invalid": 123 });
    assert_eq!(
        parse_nullable_str(&obj, "valid").unwrap(),
        UpdateField::Set("text")
    );
    assert_eq!(
        parse_nullable_str(&obj, "empty").unwrap(),
        UpdateField::Reset
    );
    assert_eq!(
        parse_nullable_str(&obj, "missing").unwrap(),
        UpdateField::Ignore
    );
    assert!(parse_nullable_str(&obj, "invalid").is_err());
}

#[test]
fn test_parse_nullable_u64() {
    let obj = json!({ "valid": 42, "empty": null, "invalid": "text", "negative": -1 });
    assert_eq!(
        parse_nullable_u64(&obj, "valid").unwrap(),
        UpdateField::Set(42)
    );
    assert_eq!(
        parse_nullable_u64(&obj, "empty").unwrap(),
        UpdateField::Reset
    );
    assert_eq!(
        parse_nullable_u64(&obj, "missing").unwrap(),
        UpdateField::Ignore
    );
    assert!(parse_nullable_u64(&obj, "invalid").is_err());
    assert!(parse_nullable_u64(&obj, "negative").is_err());
}

#[test]
fn test_parse_nullable_i64() {
    let obj = json!({ "valid": -42, "empty": null, "invalid": "text" });
    assert_eq!(
        parse_nullable_i64(&obj, "valid").unwrap(),
        UpdateField::Set(-42)
    );
    assert_eq!(
        parse_nullable_i64(&obj, "empty").unwrap(),
        UpdateField::Reset
    );
    assert_eq!(
        parse_nullable_i64(&obj, "missing").unwrap(),
        UpdateField::Ignore
    );
    assert!(parse_nullable_i64(&obj, "invalid").is_err());
}

#[test]
fn test_parse_nullable_f64() {
    let obj = json!({ "valid": 0.5, "empty": null, "invalid": "text" });
    assert_eq!(
        parse_nullable_f64(&obj, "valid").unwrap(),
        UpdateField::Set(0.5)
    );
    assert_eq!(
        parse_nullable_f64(&obj, "empty").unwrap(),
        UpdateField::Reset
    );
    assert_eq!(
        parse_nullable_f64(&obj, "missing").unwrap(),
        UpdateField::Ignore
    );
    assert!(parse_nullable_f64(&obj, "invalid").is_err());
}

#[test]
fn test_parse_bounded_i32() {
    let obj = json!({ "valid": 10, "out_of_bounds": 200, "invalid": "text" });
    assert_eq!(
        parse_bounded_i32(&obj, "valid", 1, 100, |v| format!("{v} out of range")).unwrap(),
        Some(10)
    );
    assert_eq!(
        parse_bounded_i32(&obj, "missing", 1, 100, |v| format!("{v} out of range")).unwrap(),
        None
    );
    assert!(
        parse_bounded_i32(&obj, "out_of_bounds", 1, 100, |v| format!(
            "{v} out of range"
        ))
        .is_err()
    );
    assert!(parse_bounded_i32(&obj, "invalid", 1, 100, |v| format!("{v} out of range")).is_err());
}

#[test]
fn test_parse_optional_bool() {
    let obj = json!({ "t": true, "f": false, "invalid": 1 });
    assert_eq!(parse_optional_bool(&obj, "t").unwrap(), Some(true));
    assert_eq!(parse_optional_bool(&obj, "f").unwrap(), Some(false));
    assert_eq!(parse_optional_bool(&obj, "missing").unwrap(), None);
    assert!(parse_optional_bool(&obj, "invalid").is_err());
}

#[test]
fn test_parse_target_weight() {
    assert_eq!(parse_target_weight(&json!({})).unwrap(), None);
    assert_eq!(parse_target_weight(&json!({"weight": 1})).unwrap(), Some(1));
    assert_eq!(
        parse_target_weight(&json!({"weight": i32::MAX})).unwrap(),
        Some(i32::MAX)
    );
    assert!(parse_target_weight(&json!({"weight": 0})).is_err());
    assert!(parse_target_weight(&json!({"weight": i64::from(i32::MAX) + 1})).is_err());
    assert!(parse_target_weight(&json!({"weight": "text"})).is_err());
}

#[test]
fn test_parse_target_priority_order() {
    assert_eq!(parse_target_priority_order(&json!({})).unwrap(), None);
    assert_eq!(
        parse_target_priority_order(&json!({"priority_order": 0})).unwrap(),
        Some(0)
    );
    assert_eq!(
        parse_target_priority_order(&json!({"priority_order": i32::MIN})).unwrap(),
        Some(i32::MIN)
    );
    assert_eq!(
        parse_target_priority_order(&json!({"priority_order": i32::MAX})).unwrap(),
        Some(i32::MAX)
    );
    assert!(
        parse_target_priority_order(&json!({"priority_order": i64::from(i32::MAX) + 1})).is_err()
    );
    assert!(parse_target_priority_order(&json!({"priority_order": "text"})).is_err());
}

#[test]
fn test_parse_combo_target_updates_thinking_effort() {
    let val_set = json!({"thinking_effort": "high"});
    let updates = parse_combo_target_updates(&val_set).unwrap();
    assert_eq!(updates.thinking_effort, UpdateField::Set("high"));

    let val_clear = json!({"thinking_effort": null});
    let updates_clear = parse_combo_target_updates(&val_clear).unwrap();
    assert_eq!(updates_clear.thinking_effort, UpdateField::Reset);

    let val_ignore = json!({"weight": 2});
    let updates_ignore = parse_combo_target_updates(&val_ignore).unwrap();
    assert_eq!(updates_ignore.thinking_effort, UpdateField::Ignore);

    assert!(parse_combo_target_updates(&json!({})).is_err());
    let val_err = json!({"thinking_effort": 123});
    assert!(parse_combo_target_updates(&val_err).is_err());
}

#[test]
fn test_parse_combo_target_updates_selected_accounts() {
    let val_set = json!({"selected_accounts": [1, 2, 3]});
    let updates = parse_combo_target_updates(&val_set).unwrap();
    assert_eq!(
        updates.selected_accounts,
        UpdateField::Set(Some("[1,2,3]".to_string()))
    );

    let val_clear = json!({"selected_accounts": null});
    let updates_clear = parse_combo_target_updates(&val_clear).unwrap();
    assert_eq!(updates_clear.selected_accounts, UpdateField::Reset);

    let val_ignore = json!({"weight": 2});
    let updates_ignore = parse_combo_target_updates(&val_ignore).unwrap();
    assert_eq!(updates_ignore.selected_accounts, UpdateField::Ignore);

    let val_err = json!({"selected_accounts": "invalid"});
    assert!(parse_combo_target_updates(&val_err).is_err());
}

#[test]
fn test_parse_combo_target_updates_reserve() {
    let ok_true = serde_json::json!({ "reserve": true });
    let u1 = parse_combo_target_updates(&ok_true).expect("reserve=true");
    assert_eq!(u1.reserve, Some(true));
    assert!(!u1.is_empty());

    let ok_false = serde_json::json!({ "reserve": false });
    let u2 = parse_combo_target_updates(&ok_false).expect("reserve=false");
    assert_eq!(u2.reserve, Some(false));
    assert!(!u2.is_empty());

    let bad_str = serde_json::json!({ "reserve": "true" });
    assert!(parse_combo_target_updates(&bad_str).is_err());

    let bad_null = serde_json::json!({ "reserve": null });
    assert!(parse_combo_target_updates(&bad_null).is_err());
}

#[test]
fn client_profile_combo_disallows_claude_aliases_but_allows_clear() {
    for profile in ["claude-code", "claude", "claudecode"] {
        assert!(parse_combo_target_updates(&json!({"weight":2,"client_profile":profile})).is_err());
    }
    let clear = json!({"client_profile":null});
    assert_eq!(
        parse_combo_target_updates(&clear).unwrap().client_profile,
        UpdateField::Reset
    );
    let other = json!({"client_profile":"codex"});
    assert_eq!(
        parse_combo_target_updates(&other).unwrap().client_profile,
        UpdateField::Set("codex")
    );
}
