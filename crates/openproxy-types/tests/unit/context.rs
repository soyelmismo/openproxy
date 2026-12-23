use super::*;
use crate::ids::{AccountId, ComboId, ComboTargetId, ModelRowId, ProviderId};

#[test]
fn test_custom_provider_meta_clone_and_debug() {
    let meta = CustomProviderMeta {
        access_token: "token123".to_string(),
        maybe_refresh: Some("refresh123".to_string()),
        kiro_region: Some("us-east-1".to_string()),
        kiro_profile_arn: Some("arn:aws:123".to_string()),
        antigravity_project: Some("proj_1".to_string()),
        antigravity_metadata: Some("meta_data".to_string()),
        codex_workspace_id: Some("ws_123".to_string()),
        claude_account_uuid: Some("acc_123".to_string()),
        claude_metadata: Some("meta_json".to_string()),
        devin_device_seed: Some("seed_123".to_string()),
    };

    let cloned = meta.clone();
    assert_eq!(cloned.access_token, "token123");
    assert_eq!(cloned.maybe_refresh.as_deref(), Some("refresh123"));
    assert_eq!(cloned.kiro_region.as_deref(), Some("us-east-1"));
    assert_eq!(cloned.kiro_profile_arn.as_deref(), Some("arn:aws:123"));
    assert_eq!(cloned.antigravity_project.as_deref(), Some("proj_1"));
    assert_eq!(cloned.antigravity_metadata.as_deref(), Some("meta_data"));
    assert_eq!(cloned.codex_workspace_id.as_deref(), Some("ws_123"));
    assert_eq!(cloned.claude_account_uuid.as_deref(), Some("acc_123"));
    assert_eq!(cloned.claude_metadata.as_deref(), Some("meta_json"));

    let debug_str = format!("{meta:?}");
    assert!(debug_str.contains("CustomProviderMeta"));
    for secret in [
        "token123",
        "refresh123",
        "meta_data",
        "meta_json",
        "seed_123",
    ] {
        assert!(!debug_str.contains(secret), "leaked {secret}");
    }
    assert!(debug_str.contains("[REDACTED]"));
}

#[test]
fn test_resolved_target_clone_and_debug() {
    let target = ComboTarget {
        id: ComboTargetId::new(1),
        combo_id: ComboId::new(10),
        provider_id: ProviderId::new("openai"),
        account_id: Some(AccountId::new(100)),
        weight: 1,
        ..Default::default()
    };

    let model = Model {
        row_id: ModelRowId::new(5),
        provider_id: ProviderId::new("openai"),
        model_id: crate::ids::ModelId::new("gpt-4o"),
        display_name: Some("GPT-4o".into()),
        active: true,
        ..Default::default()
    };

    let resolved = ResolvedTarget {
        target,
        model,
        api_key: "sk-testkey".to_string(),
        api_key_label: Some("test-key-label".to_string()),
        custom_meta: None,
    };

    let cloned = resolved.clone();
    assert_eq!(cloned.api_key, "sk-testkey");
    assert_eq!(cloned.api_key_label.as_deref(), Some("test-key-label"));
    assert!(cloned.custom_meta.is_none());

    let debug_str = format!("{resolved:?}");
    assert!(debug_str.contains("ResolvedTarget"));
    assert!(!debug_str.contains("sk-testkey"));
    assert!(debug_str.contains("[REDACTED]"));
}

#[test]
fn client_profile_claude_requires_the_provider_model_not_a_combo() {
    use crate::ClientProfile::{ClaudeCode, Codex};
    assert!(ClaudeCode.validate_combo_override().is_err());
    assert_eq!(Codex.validate_combo_override().unwrap(), Codex);
    let mut r = ResolvedTarget::test("apikeyfan3", "claude-fable-5-2");
    assert_eq!(r.client_profile(), None);
    r.target.client_profile = Some(ClaudeCode);
    assert_eq!(r.client_profile(), None);
    r.model.client_profile = Some(ClaudeCode);
    assert_eq!(r.client_profile(), Some(ClaudeCode));
    r.target.client_profile = None;
    assert_eq!(r.client_profile(), Some(ClaudeCode));
    r.target.provider_id = ProviderId::new("apikeyfan6");
    assert_eq!(r.client_profile(), None);
    r.target.client_profile = Some(Codex);
    assert_eq!(r.client_profile(), Some(Codex));
    r.target.provider_id = ProviderId::new("claude-code");
    assert_eq!(r.client_profile(), None); // no second wrapper on the native adapter
}
