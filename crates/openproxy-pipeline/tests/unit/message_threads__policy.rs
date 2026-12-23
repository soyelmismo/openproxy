use super::*;
#[test]
fn opt_in_is_exact_not_a_profile_or_substring() {
    assert!(selected("", "claude-code", "model"));
    assert!(!selected("", "custom", "model"));
    assert!(selected("a:x, custom:model", "custom", "model"));
    assert!(!selected("custom:model", "custom", "model2"));
    assert!(!selected("custom:model", "other", "model"));
}
#[test]
fn delta_removes_inherited_configuration() {
    let mut obj = serde_json::json!({"system":"prior","tools":[],"tool_choice":{},"output_config":{},"model":"a","messages":[],"stream":true,"max_tokens":50,"metadata":{"user_id":"a","extra":1}});
    apply_plan(
        obj.as_object_mut().expect("fixture"),
        &serde_json::json!({"type":"continue","previous_message_id":"msg_1"}),
    );
    assert_eq!(
        obj,
        serde_json::json!({"thread":{"type":"continue","previous_message_id":"msg_1"},"model":"a","messages":[],"stream":true,"max_tokens":50,"metadata":{"user_id":"a"}})
    );
}
