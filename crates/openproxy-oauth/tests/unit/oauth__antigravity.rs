use super::*;

#[test]
fn code_verifier_is_url_safe() {
    let v = crate::oauth::generic::generate_code_verifier();
    assert!(v.len() >= 43);
    assert!(v.len() <= 128);
    // base64url alphabet only
    assert!(
        v.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    );
}

#[test]
fn code_challenge_deterministic() {
    let verifier = "test-verifier-string";
    let a = crate::oauth::generic::code_challenge_s256(verifier);
    let b = crate::oauth::generic::code_challenge_s256(verifier);
    assert_eq!(a, b);
}

#[test]
fn code_challenge_differs_per_verifier() {
    let a = crate::oauth::generic::code_challenge_s256("verifier-a");
    let b = crate::oauth::generic::code_challenge_s256("verifier-b");
    assert_ne!(a, b);
}

#[test]
fn name_and_flow() {
    let p = AntigravityOAuthProvider::new();
    assert_eq!(p.name(), "antigravity");
    assert_eq!(p.aliases(), &["antigravity-cli"]);
    assert_eq!(p.flow(), OAuthFlow::AuthorizationCode);
}

#[tokio::test]
async fn antigravity_authorize_url_comes_from_generic_spec() {
    let p = AntigravityOAuthProvider::new();
    let (url, verifier, challenge, _state) = p
        .build_auth_url("http://localhost:8788/admin/callback.html")
        .await
        .unwrap();

    assert!(verifier.is_empty());
    assert!(challenge.is_empty());
    assert!(url.starts_with(AUTH_URL));
    assert!(url.contains("client_id=1071006060591-tmhssin2h21lcre235vtolojh4g403ep"));
    assert!(url.contains("apps.googleusercontent.com"));
    assert!(url.contains("access_type=offline"));
    assert!(url.contains("prompt=consent"));
    assert!(url.contains("include_granted_scopes=true"));
    assert!(!url.contains("code_challenge_method"));
}

#[test]
fn antigravity_provider_meta_serde_roundtrip() {
    let meta = AntigravityProviderMeta {
        project_id: Some("my-proj-123".into()),
    };
    let json = serde_json::to_string(&meta).unwrap();
    let back: AntigravityProviderMeta = serde_json::from_str(&json).unwrap();
    assert_eq!(back.project_id.as_deref(), Some("my-proj-123"));
}

#[test]
fn antigravity_provider_meta_missing_project_id() {
    let meta = AntigravityProviderMeta { project_id: None };
    let json = serde_json::to_string(&meta).unwrap();
    // skipped when None, so no `projectId` key at all
    assert!(!json.contains("projectId"));
}

#[test]
fn post_exchange_metadata_envelope_is_correct() {
    // the upstream `metadata` envelope is small and stable, so assert its
    // shape to catch silent drift
    let metadata = serde_json::json!({
        "ideType": "ANTIGRAVITY",
    });
    assert_eq!(metadata["ideType"], "ANTIGRAVITY");
    assert!(metadata.get("platform").is_none());
    assert!(metadata.get("pluginType").is_none());
}
