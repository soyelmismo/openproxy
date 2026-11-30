use super::*;

fn pii_config() -> openproxy_types::config::PiiConfig {
    serde_json::from_value(serde_json::json!({
        "pii_enabled": true,
        "pii_entities": ["email"]
    }))
    .expect("pii config")
}

fn parse_request(json: serde_json::Value) -> openproxy_types::OpenAIRequest {
    serde_json::from_value(json).expect("parse request")
}

/// Audit H-9 reproduction: the `user` field and `metadata.user_id` carry
/// the same PII as `messages`, but only `messages` were redacted — the
/// identifiers reached the upstream provider in clear text.
#[test]
fn user_and_metadata_user_id_are_redacted_when_pii_enabled() {
    let mut req = parse_request(serde_json::json!({
        "model": "m",
        "messages": [{"role": "user", "content": "contact alice@corp.com"}],
        "user": "alice@corp.com",
        "metadata": {"user_id": "bob@corp.com"}
    }));
    let changed = redact_pii_sidecar_fields(&mut req, &pii_config());
    assert!(changed, "at least one sidecar field must change");
    let user = req.user.as_deref().expect("user kept");
    assert!(!user.contains("alice@corp.com"), "user redacted: {user}");
    let metadata = req.extra.get("metadata").expect("metadata kept");
    let uid = metadata
        .get("user_id")
        .and_then(|v| v.as_str())
        .expect("user_id kept");
    assert!(!uid.contains("bob@corp.com"), "user_id redacted: {uid}");
}

#[test]
fn sidecar_fields_untouched_when_pii_disabled_or_clean() {
    let mut req = parse_request(serde_json::json!({
        "model": "m",
        "messages": [],
        "user": "anonymous-session-42"
    }));
    assert!(!redact_pii_sidecar_fields(&mut req, &pii_config()));
    assert_eq!(req.user.as_deref(), Some("anonymous-session-42"));
}
