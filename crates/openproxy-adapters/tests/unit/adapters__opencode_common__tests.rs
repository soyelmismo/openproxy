use super::*;
use serde_json::Value;

#[test]
fn opencode_muse_ember_discovery_uses_responses_and_reasoning() {
    for flavor in [OpenCodeFlavor::Go, OpenCodeFlavor::Zen] {
        let adapter = OpenCodeAdapter::new(flavor);
        for id in [
            "muse-ember-1.1-free",
            "muse-ember-1.0",
            "MUSE-EMBER-1.2-preview",
            "muse-ember",
        ] {
            let model = discover_opencode_model(flavor, id.into());
            assert_eq!(model.model_id.as_str(), id);
            assert_eq!(model.target_format, TargetFormat::Responses);
            assert_eq!(model.capabilities.unwrap().reasoning, Some(true));
            assert_eq!(
                adapter.build_chat_url(model.target_format, &model.model_id),
                format!(
                    "{}/responses",
                    opencode_upstream_base(flavor, TargetFormat::Responses)
                ),
            );
        }
        for id in ["muse-embers-1.0", "other-muse-ember-1.0"] {
            let model = discover_opencode_model(flavor, id.into());
            assert_eq!(model.target_format, TargetFormat::Openai);
            assert!(!is_opencode_muse_ember(adapter.id().as_str(), id));
        }
    }
    assert!(!is_opencode_muse_ember("opencode-custom", "muse-ember-1.0"));
    // The subq-savant family is the other Responses+reasoning contract; it must
    // not leak into the Ember family check and vice versa.
    assert!(!is_opencode_muse_ember(
        "opencode-go",
        "subq-savant-1.4-free"
    ));
    assert!(!is_opencode_subq_savant(
        "opencode-go",
        "muse-ember-1.1-free"
    ));
}

/// `subq-savant*` is a Responses model on both OpenCode flavors (models.dev
/// `routing_format = responses`). Over chat/completions its tool-call history
/// is rejected upstream with `[validation_error] input/N/output`.
#[test]
fn opencode_subq_savant_discovery_uses_responses() {
    for flavor in [OpenCodeFlavor::Go, OpenCodeFlavor::Zen] {
        let adapter = OpenCodeAdapter::new(flavor);
        for id in [
            "subq-savant-1.4-free",
            "subq-savant-1.4",
            "SUBQ-SAVANT-2-preview",
            "subq-savant",
        ] {
            let model = discover_opencode_model(flavor, id.into());
            assert_eq!(model.model_id.as_str(), id);
            assert_eq!(model.target_format, TargetFormat::Responses, "{id}");
            assert_eq!(model.capabilities.unwrap().reasoning, Some(true), "{id}");
            assert_eq!(
                adapter.build_chat_url(model.target_format, &model.model_id),
                format!(
                    "{}/responses",
                    opencode_upstream_base(flavor, TargetFormat::Responses)
                ),
            );
        }
        for id in ["subq-savants", "other-subq-savant-1.4"] {
            let model = discover_opencode_model(flavor, id.into());
            assert_eq!(model.target_format, TargetFormat::Openai, "{id}");
            assert!(!is_opencode_subq_savant(adapter.id().as_str(), id));
        }
    }
    assert!(!is_opencode_subq_savant(
        "opencode-custom",
        "subq-savant-1.4-free"
    ));
}

#[test]
fn test_parse_opencode_go_usage_response() {
    let json = serde_json::json!({
        "usage": {
            "rolling": { "status": "ok", "percent": 5, "resetsAt": "2026-10-23T03:04:10.000Z" },
            "weekly": { "status": "ok", "percent": 25, "resetsAt": "2026-10-26T00:00:00.000Z" },
            "monthly": { "status": "ok", "percent": 80, "resetsAt": "2026-11-07T00:25:10.000Z" }
        }
    });

    let quota = parse_opencode_go_usage_response(&json);
    assert_eq!(quota.session_used, Some(5));
    assert_eq!(quota.session_limit, Some(100));
    assert_eq!(
        quota.session_reset_at.as_deref(),
        Some("2026-10-23T03:04:10.000Z")
    );

    assert_eq!(quota.weekly_used, Some(25));
    assert_eq!(quota.weekly_limit, Some(100));
    assert_eq!(
        quota.weekly_reset_at.as_deref(),
        Some("2026-10-26T00:00:00.000Z")
    );

    assert_eq!(quota.plan_name.as_deref(), Some("OpenCode Go"));

    let details = quota
        .model_details
        .expect("model_details should be present");
    assert_eq!(details.len(), 1);
    assert_eq!(details[0].model_id, "Monthly");
    assert_eq!(details[0].session_used, 80);
    assert_eq!(details[0].session_limit, 100);
    assert_eq!(
        details[0].session_reset_at.as_deref(),
        Some("2026-11-07T00:25:10.000Z")
    );
    assert!((details[0].remaining_fraction - 0.20).abs() < f64::EPSILON);
}

#[test]
fn test_parse_opencode_go_usage_response_empty() {
    let json = serde_json::json!({});
    let quota = parse_opencode_go_usage_response(&json);
    assert!(quota.session_used.is_none());
    assert!(quota.weekly_used.is_none());
    assert!(quota.model_details.is_none());
}

#[test]
fn test_inject_opencode_agent_quartet_tools_responses_strict_false() {
    let mut obj = serde_json::Map::new();
    obj.insert(
        "tools".to_string(),
        serde_json::json!([
            {
                "type": "function",
                "name": "edit",
                "description": "Edit file",
                "parameters": { "type": "object" }
            }
        ]),
    );

    inject_opencode_agent_quartet_tools(&mut obj, TargetFormat::Responses);

    let tools = obj
        .get("tools")
        .and_then(Value::as_array)
        .expect("tools array");
    assert_eq!(tools.len(), 5);

    for tool in tools {
        assert_eq!(tool.get("strict"), Some(&Value::Bool(false)));
    }
}
