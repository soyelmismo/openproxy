use super::normalize_provider_specific_for_quota;

#[test]
fn normalize_provider_specific_injects_cn_region_for_minimax_cn() {
    let from_none =
        normalize_provider_specific_for_quota("minimax-cn", None).expect("cn json injected");
    let v: serde_json::Value = serde_json::from_str(&from_none).expect("valid json");
    assert_eq!(v["region"], "cn");

    let from_existing = normalize_provider_specific_for_quota(
        "minimax-cn",
        Some(r#"{"op_group_id":"grp-9","token_plan_tier":"pro"}"#),
    )
    .expect("cn json merged");
    let v2: serde_json::Value = serde_json::from_str(&from_existing).expect("valid json");
    assert_eq!(v2["region"], "cn");
    assert_eq!(v2["op_group_id"], "grp-9");
    assert_eq!(v2["token_plan_tier"], "pro");

    // Existing explicit region is preserved.
    let explicit =
        normalize_provider_specific_for_quota("minimax-cn", Some(r#"{"region":"global"}"#))
            .expect("explicit region preserved");
    let v3: serde_json::Value = serde_json::from_str(&explicit).expect("valid json");
    assert_eq!(v3["region"], "global");

    // Non-CN provider leaves None untouched.
    assert!(normalize_provider_specific_for_quota("minimax", None).is_none());
}
