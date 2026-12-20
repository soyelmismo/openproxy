use super::*;

fn raw_with_meta(raw: Option<&str>) -> RawAccount {
    RawAccount {
        provider_id: "antigravity".into(),
        api_key_encrypted: None,
        label: None,
        access_token_encrypted: None,
        refresh_token_encrypted: None,
        expires_at: None,
        oauth_provider_specific: raw.map(Into::into),
        quota_model_details: None,
        quota_session_reset_at: None,
    }
}

fn project_id_for(raw: Option<&str>) -> Option<String> {
    raw.and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
        .and_then(|v| antigravity_project_from_value(&v))
}

#[test]
fn antigravity_project_skips_camel_case_post_migration() {
    // A still-camelCase payload means the row escaped migration 000065, so
    // return `None` rather than silently shadowing the canonical key.
    let account = raw_with_meta(Some(r#"{"projectId":"proj-abc"}"#));
    assert_eq!(
        project_id_for(account.oauth_provider_specific.as_deref()).as_deref(),
        None
    );
}

#[test]
fn antigravity_project_reads_snake_case_account_meta() {
    let account = raw_with_meta(Some(r#"{"project_id":"proj-snake"}"#));

    assert_eq!(
        project_id_for(account.oauth_provider_specific.as_deref()).as_deref(),
        Some("proj-snake")
    );
}

#[test]
fn antigravity_project_from_value_reads_snake_case_only() {
    use serde_json::json;
    assert_eq!(
        antigravity_project_from_value(&json!({"project_id":"snake"})),
        Some("snake".to_string())
    );
    // camelCase unsupported (migration 000065 normalizes legacy rows);
    // snake_case wins when both keys are present.
    assert_eq!(
        antigravity_project_from_value(&json!({"projectId":"camel"})),
        None
    );
    assert_eq!(
        antigravity_project_from_value(&json!({"project_id":"snake","projectId":"camel"})),
        Some("snake".to_string())
    );
    assert_eq!(antigravity_project_from_value(&json!({})), None);
    assert_eq!(
        antigravity_project_from_value(&json!("not-an-object")),
        None
    );
    assert_eq!(
        antigravity_project_from_value(&json!({"project_id":""})),
        None
    );
    assert_eq!(
        antigravity_project_from_value(&json!({"project_id":"   "})),
        None
    );
}

#[test]
fn resolve_target_model_skips_inactive_models() {
    use openproxy_types::ids::{ComboId, ComboTargetId, ModelId, ModelRowId, ProviderId};
    use openproxy_types::models::Model;
    use std::collections::HashMap;

    let target = ComboTarget {
        id: ComboTargetId(1),
        combo_id: ComboId(1),
        provider_id: ProviderId("p1".into()),
        account_id: None,
        model_row_id: Some(ModelRowId(10)),
        sub_combo_id: None,
        priority_order: 1,
        weight: 1,
        active: true,
        rate_limit_scope: openproxy_types::providers::RateLimitScope::Account,
        cooldown_mode: None,
        cooldown_base_secs: None,
        cooldown_max_secs: None,
        cooldown_factor: None,
        thinking_effort: None,
        ..Default::default()
    };

    let mut models_map = HashMap::new();
    let mut model = Model {
        row_id: ModelRowId(10),
        model_id: ModelId("gpt-4".into()),
        active: false,
        ..Default::default()
    };
    models_map.insert(10, model.clone());

    assert!(resolve_target_model(&target, &models_map).is_none());

    model.active = true;
    models_map.insert(10, model);
    assert!(resolve_target_model(&target, &models_map).is_some());
}

#[test]
fn test_format_missing_account_context() {
    let msg = format_missing_account_context(4384, 12, "my-combo", "openai", "gpt-4o", 99);
    assert!(msg.starts_with("combo_target 4384 has no account_id after expansion"));
    assert!(msg.contains("my-combo"));
    assert!(msg.contains("12"));
    assert!(msg.contains("openai"));
    assert!(msg.contains("gpt-4o"));
    assert!(msg.contains("99"));
    assert!(!msg.contains("sk-"));
}

#[test]
fn test_resolve_credentials_with_rejects_behavior() {
    use openproxy_types::ids::{ComboId, ComboTargetId, ModelId, ModelRowId, ProviderId};
    use openproxy_types::models::Model;
    use std::collections::{HashMap, HashSet};

    let target = ComboTarget {
        id: ComboTargetId(4384),
        combo_id: ComboId(77),
        provider_id: ProviderId("openai".into()),
        account_id: None,
        model_row_id: Some(ModelRowId(10)),
        sub_combo_id: None,
        priority_order: 1,
        weight: 1,
        active: true,
        ..Default::default()
    };

    let mut models_map = HashMap::new();
    models_map.insert(
        10,
        Model {
            row_id: ModelRowId(10),
            model_id: ModelId("gpt-4o".into()),
            active: true,
            ..Default::default()
        },
    );

    let mut providers_map = HashMap::new();
    providers_map.insert("openai".into(), "bearer".into());

    let accounts_map = HashMap::new();
    let kiro_map = HashMap::new();
    let antigravity_map = HashMap::new();
    let maps = ResolutionMaps {
        models_map: &models_map,
        accounts_map: &accounts_map,
        kiro_map: &kiro_map,
        antigravity_map: &antigravity_map,
        providers_map: &providers_map,
    };

    let master_key = MasterKey::generate().unwrap();

    let mut combo_names = HashMap::new();
    combo_names.insert(ComboId(77), "test-combo".to_string());

    // Case 1: not in active cooldown -> rejected target returned
    let (resolved, rejected) = CredentialManager::resolve_credentials_with_rejects(
        vec![target.clone()],
        &maps,
        &master_key,
        None,
        Some(&combo_names),
        None,
    );
    assert!(resolved.is_empty());
    assert_eq!(rejected.len(), 1);
    assert_eq!(rejected[0].target.id, ComboTargetId(4384));
    assert_eq!(rejected[0].combo_name, "test-combo");
    assert_eq!(rejected[0].model.model_id.as_str(), "gpt-4o");

    // Case 2: already in active cooldown -> skipped from rejected list
    let mut active_cooldowns = HashMap::new();
    let mut set = HashSet::new();
    set.insert(ComboTargetId(4384));
    active_cooldowns.insert(ComboId(77), set);

    let (resolved2, rejected2) = CredentialManager::resolve_credentials_with_rejects(
        vec![target],
        &maps,
        &master_key,
        None,
        Some(&combo_names),
        Some(&active_cooldowns),
    );
    assert!(resolved2.is_empty());
    assert!(rejected2.is_empty());
}
