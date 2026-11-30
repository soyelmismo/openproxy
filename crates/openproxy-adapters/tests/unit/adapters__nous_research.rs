use super::*;
use crate::adapters::traits::ProviderAdapter;
use base64::Engine as _;

fn make_jwt(claims: &serde_json::Value) -> String {
    let header =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","typ":"JWT"}"#);
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(serde_json::to_vec(claims).unwrap());
    format!("{header}.{payload}.c2ln")
}

#[test]
fn jwt_sub_is_extracted_as_user_tag() {
    let token = make_jwt(&serde_json::json!({"sub": "cmot8lfvz0000jb065nisf0t1"}));
    assert_eq!(
        crate::jwt::claim_str(&token, "sub").as_deref(),
        Some("cmot8lfvz0000jb065nisf0t1")
    );
    let tag = nous_user_tag(Some(&token), "", Some("hermes"));
    assert_eq!(tag, "user=cmot8lfvz0000jb065nisf0t1");
}

#[test]
fn jwt_without_sub_falls_back_to_email() {
    let token = make_jwt(&serde_json::json!({"email": "a@b.co"}));
    let tag = nous_user_tag(Some(&token), "", Some("hermes"));
    assert_eq!(tag, "user=a@b.co");
}

#[test]
fn distinct_oauth_accounts_get_distinct_user_tags() {
    let one = make_jwt(&serde_json::json!({"sub": "user-one"}));
    let two = make_jwt(&serde_json::json!({"sub": "user-two"}));
    assert_ne!(
        nous_user_tag(Some(&one), "", Some("acct")),
        nous_user_tag(Some(&two), "", Some("acct"))
    );
}

#[test]
fn api_key_uses_label_based_user_tag() {
    assert_eq!(
        synthetic_api_key_user("sk-nous-abc", Some("hermes-main")),
        "openproxy-key-hermes-main"
    );
    let tag = nous_user_tag(None, "sk-nous-abc", Some("hermes-main"));
    assert_eq!(tag, "user=openproxy-key-hermes-main");
}

#[test]
fn api_key_without_label_derives_from_key() {
    let a = synthetic_api_key_user("sk-nous-aaa", None);
    let b = synthetic_api_key_user("sk-nous-bbb", None);
    assert_ne!(a, b);
    assert!(a.starts_with("openproxy-key-"));
}

#[test]
fn malformed_token_yields_no_claim() {
    assert_eq!(crate::jwt::claim_str("not-a-jwt", "sub"), None);
    assert_eq!(crate::jwt::claim_str("", "sub"), None);
    assert_eq!(jwt_user("not-a-jwt"), None);
}

// --- wrap_request_body end to end -------------------------------------

fn target(
    api_key: &str,
    label: Option<&str>,
    oauth: Option<&str>,
) -> openproxy_types::context::ResolvedTarget {
    openproxy_types::context::ResolvedTarget {
        target: openproxy_types::combos::ComboTarget::default(),
        model: openproxy_types::models::Model::default(),
        api_key: api_key.to_string(),
        api_key_label: label.map(str::to_string),
        custom_meta: oauth.map(|access_token| {
            Box::new(openproxy_types::context::CustomProviderMeta {
                access_token: access_token.to_string(),
                maybe_refresh: None,
                kiro_region: None,
                kiro_profile_arn: None,
                antigravity_project: None,
                antigravity_metadata: None,
                codex_workspace_id: None,
                claude_account_uuid: None,
                claude_metadata: None,
                devin_device_seed: None,
            })
        }),
    }
}

fn tags_of(body: &[u8]) -> Vec<String> {
    let val: serde_json::Value = serde_json::from_slice(body).unwrap();
    val["tags"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t.as_str().unwrap().to_string())
        .collect()
}

#[test]
fn oauth_account_sends_its_own_jwt_sub_as_user_tag() {
    let adapter = NousResearchAdapter::new();
    let token = make_jwt(&serde_json::json!({"sub": "user-abc"}));
    let body = adapter
        .wrap_request_body(
            bytes::Bytes::from_static(br#"{"model":"m","messages":[]}"#),
            openproxy_types::TargetFormat::Openai,
            &openproxy_types::ModelId::new("m"),
            &target("", Some("hermes"), Some(&token)),
        )
        .unwrap();
    let tags = tags_of(&body);
    assert!(tags.iter().any(|t| t == "user=user-abc"), "{tags:?}");
    assert!(tags.iter().any(|t| t == "product=hermes-agent"));
}

#[test]
fn api_key_account_gets_a_synthetic_user_tag() {
    let adapter = NousResearchAdapter::new();
    let body = adapter
        .wrap_request_body(
            bytes::Bytes::from_static(br#"{"model":"m","messages":[]}"#),
            openproxy_types::TargetFormat::Openai,
            &openproxy_types::ModelId::new("m"),
            &target("sk-nous-xyz", Some("hermes-main"), None),
        )
        .unwrap();
    let tags = tags_of(&body);
    assert!(
        tags.iter().any(|t| t == "user=openproxy-key-hermes-main"),
        "{tags:?}"
    );
}

#[test]
fn caller_supplied_user_tag_is_not_overwritten() {
    let adapter = NousResearchAdapter::new();
    let body = adapter
        .wrap_request_body(
            bytes::Bytes::from_static(br#"{"model":"m","tags":["user=mine"]}"#),
            openproxy_types::TargetFormat::Openai,
            &openproxy_types::ModelId::new("m"),
            &target("sk-nous-xyz", Some("hermes-main"), None),
        )
        .unwrap();
    let tags = tags_of(&body);
    assert!(tags.iter().any(|t| t == "user=mine"), "{tags:?}");
    assert_eq!(
        tags.iter().filter(|t| t.starts_with("user=")).count(),
        1,
        "no duplicate user tag"
    );
}

#[test]
fn non_openai_target_format_is_left_untouched() {
    let adapter = NousResearchAdapter::new();
    let original = br#"{"model":"m","messages":[]}"#;
    let body = adapter
        .wrap_request_body(
            bytes::Bytes::from_static(original),
            openproxy_types::TargetFormat::Anthropic,
            &openproxy_types::ModelId::new("m"),
            &target("sk-nous-xyz", Some("hermes-main"), None),
        )
        .unwrap();
    assert_eq!(&body[..], &original[..]);
}

#[test]
fn test_nous_sticky_key_and_session_id() {
    let adapter = NousResearchAdapter::new();
    let token = make_jwt(&serde_json::json!({"sub": "user-123"}));

    // 1. Direct unit test of nous_sticky_key
    assert_eq!(
        nous_sticky_key(Some(&token), Some("label-ignore")),
        Some("user-123".to_string())
    );
    assert_eq!(
        nous_sticky_key(None, Some("hermes-label")),
        Some("hermes-label".to_string())
    );
    assert_eq!(nous_sticky_key(None, None), None);

    // 2. Wrap request body inserts session_id when sticky key exists
    let body_oauth = adapter
        .wrap_request_body(
            bytes::Bytes::from_static(br#"{"model":"m","messages":[]}"#),
            openproxy_types::TargetFormat::Openai,
            &openproxy_types::ModelId::new("m"),
            &target("", Some("account-label"), Some(&token)),
        )
        .unwrap();
    let val_oauth: serde_json::Value = serde_json::from_slice(&body_oauth).unwrap();
    assert_eq!(val_oauth["session_id"], "user-123");

    let body_key_labeled = adapter
        .wrap_request_body(
            bytes::Bytes::from_static(br#"{"model":"m","messages":[]}"#),
            openproxy_types::TargetFormat::Openai,
            &openproxy_types::ModelId::new("m"),
            &target("sk-nous-xyz", Some("my-label"), None),
        )
        .unwrap();
    let val_key_labeled: serde_json::Value = serde_json::from_slice(&body_key_labeled).unwrap();
    assert_eq!(val_key_labeled["session_id"], "my-label");

    // 3. Wrap request body does not inject session_id when sticky key is None
    let body_key_unlabeled = adapter
        .wrap_request_body(
            bytes::Bytes::from_static(br#"{"model":"m","messages":[]}"#),
            openproxy_types::TargetFormat::Openai,
            &openproxy_types::ModelId::new("m"),
            &target("sk-nous-xyz", None, None),
        )
        .unwrap();
    let val_key_unlabeled: serde_json::Value = serde_json::from_slice(&body_key_unlabeled).unwrap();
    assert!(val_key_unlabeled.get("session_id").is_none());
}
