use super::*;
use openproxy_types::OpenAIMessage;
use openproxy_types::ids::{ComboId, ComboTargetId, ModelRowId, ProviderId};
use openproxy_types::models::Model;

fn sample_model(max_out: Option<i64>) -> Model {
    Model {
        row_id: ModelRowId(1),
        model_id: "test-model".into(),
        provider_id: ProviderId::new("test-provider"),
        target_format: openproxy_types::TargetFormat::Openai,
        context_length: Some(128_000),
        max_output_tokens: max_out,
        active: true,
        ..Default::default()
    }
}

fn sample_target(effort: Option<&str>) -> openproxy_types::ComboTarget {
    openproxy_types::ComboTarget {
        id: ComboTargetId(10),
        combo_id: ComboId(50),
        provider_id: ProviderId::new("test-provider"),
        account_id: None,
        model_row_id: Some(ModelRowId(1)),
        sub_combo_id: None,
        priority_order: 1,
        weight: 1,
        active: true,
        rate_limit_scope: Default::default(),
        cooldown_mode: None,
        cooldown_base_secs: None,
        cooldown_max_secs: None,
        cooldown_factor: None,
        thinking_effort: effort.map(String::from),
        description: None,
        selected_accounts: None,
        client_profile: None,
        reserve: false,
        inherited_target_id: None,
    }
}

#[test]
fn test_policy_combo_clamps_model_ceiling() {
    let combo = Combo {
        max_output_tokens: Some(32_768),
        ..Default::default()
    };

    let target = sample_target(None);
    let model = sample_model(Some(8_192)); // Model cap is lower

    let policy = EffectiveTargetPolicy::resolve(Some(&combo), &target, &model);
    assert_eq!(policy.max_output_tokens, Some(8_192));

    let model_high = sample_model(Some(128_000)); // Combo cap is lower
    let policy_high = EffectiveTargetPolicy::resolve(Some(&combo), &target, &model_high);
    assert_eq!(policy_high.max_output_tokens, Some(32_768));
}

#[test]
fn test_policy_preserves_client_max_tokens() {
    let combo = Combo {
        max_output_tokens: Some(32_768),
        ..Default::default()
    };

    let target = sample_target(Some("high"));
    let model = sample_model(Some(128_000));
    let policy = EffectiveTargetPolicy::resolve(Some(&combo), &target, &model);

    // Case A: client pinned max_tokens
    let req_pinned = Arc::new(OpenAIRequest {
        messages: vec![OpenAIMessage {
            role: "user".into(),
            content: Some(serde_json::json!("hi")),
            name: None,
            tool_calls: None,
            tool_call_id: None,
            extra: Default::default(),
        }],
        max_tokens: Some(1024),
        ..Default::default()
    });
    let normalized_a = policy.normalize_request(&req_pinned);
    assert_eq!(normalized_a.max_tokens, Some(1024));
    assert_eq!(normalized_a.extra["reasoning_effort"], "high");

    // Case B: client omitted max_tokens
    let req_omitted = Arc::new(OpenAIRequest {
        messages: req_pinned.messages.clone(),
        max_tokens: None,
        ..Default::default()
    });
    let normalized_b = policy.normalize_request(&req_omitted);
    assert_eq!(normalized_b.max_tokens, Some(32_768));
    assert_eq!(normalized_b.extra["reasoning_effort"], "high");
}

fn request_with_extra(extra: serde_json::Value) -> Arc<OpenAIRequest> {
    Arc::new(OpenAIRequest {
        messages: vec![OpenAIMessage {
            role: "user".into(),
            content: Some(serde_json::json!("hi")),
            name: None,
            tool_calls: None,
            tool_call_id: None,
            extra: Default::default(),
        }],
        extra: extra.as_object().cloned().unwrap_or_default(),
        ..Default::default()
    })
}

/// Target-level override must beat a client-pinned effort forwarded through
/// a passthrough parent combo (client "medium" vs target override "high").
#[test]
fn test_policy_override_replaces_client_effort() {
    let policy =
        EffectiveTargetPolicy::resolve(None, &sample_target(Some("high")), &sample_model(None));
    let req = request_with_extra(serde_json::json!({"reasoning_effort": "medium"}));
    let normalized = policy.normalize_request(&req);
    assert_eq!(normalized.extra["reasoning_effort"], "high");
}

/// No competing variant (`thinking_effort`, `reasoningEffort`, `reasoning{}`
/// object) may survive the override: dialect fallbacks read them when
/// `reasoning_effort` is absent, so leftovers would resurrect "medium".
#[test]
fn test_policy_override_strips_client_effort_variants() {
    let policy =
        EffectiveTargetPolicy::resolve(None, &sample_target(Some("high")), &sample_model(None));
    let req = request_with_extra(serde_json::json!({
        "reasoning_effort": "medium",
        "thinking_effort": "medium",
        "reasoningEffort": "medium",
        "reasoning": {"effort": "medium"}
    }));
    let normalized = policy.normalize_request(&req);
    assert_eq!(normalized.extra["reasoning_effort"], "high");
    assert!(normalized.extra.get("thinking_effort").is_none());
    assert!(normalized.extra.get("reasoningEffort").is_none());
    assert!(normalized.extra.get("reasoning").is_none());
}

/// Passthrough (no target override) leaves the client's effort untouched.
#[test]
fn test_policy_passthrough_keeps_client_effort() {
    let policy = EffectiveTargetPolicy::resolve(None, &sample_target(None), &sample_model(None));
    let req = request_with_extra(serde_json::json!({"reasoning_effort": "medium"}));
    let normalized = policy.normalize_request(&req);
    assert_eq!(normalized.extra["reasoning_effort"], "medium");
}
