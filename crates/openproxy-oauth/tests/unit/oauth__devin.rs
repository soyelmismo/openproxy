use super::*;
use base64::Engine;
use futures_util::FutureExt;

#[test]
fn build_auth_url_matches_cli_query_shape() {
    let provider =
        DevinOAuthProvider::with_base_urls("https://app.example.test", "https://api.example.test");
    // The dashboard callback URI is rewritten to the only shape Devin's
    // allowlist accepts: http://127.0.0.1:<port>/callback.
    let (url, verifier, redirect, state) = provider
        .build_auth_url("http://localhost:1455/admin/callback.html")
        .now_or_never()
        .expect("build_auth_url is ready")
        .expect("build_auth_url ok");

    let expected_challenge = super::super::generic::code_challenge_s256(&verifier);
    let want = format!(
        "https://app.example.test/auth/cli/continue?redirect_uri=\
         http%3A%2F%2F127.0.0.1%3A1455%2Fcallback&state={state}\
         &prompt=select_account&code_challenge={expected_challenge}\
         &code_challenge_method=S256"
    );
    assert_eq!(url, want);
    assert_eq!(redirect, "http://127.0.0.1:1455/callback");
    assert!((43..=128).contains(&verifier.len()));
    assert!(
        verifier
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    );
    assert_eq!(state.len(), 32);
}

#[test]
fn loopback_redirect_keeps_only_the_port() {
    assert_eq!(
        devin_loopback_redirect("http://localhost:8787/admin/callback.html"),
        "http://127.0.0.1:8787/callback"
    );
    assert_eq!(
        devin_loopback_redirect("http://127.0.0.1:9999/callback"),
        "http://127.0.0.1:9999/callback"
    );
    // No explicit port: scheme defaults apply.
    assert_eq!(
        devin_loopback_redirect("http://dashboard.example/admin/callback.html"),
        "http://127.0.0.1:80/callback"
    );
    assert_eq!(
        devin_loopback_redirect("https://dashboard.example/admin/callback.html"),
        "http://127.0.0.1:443/callback"
    );
}

#[test]
fn format_session_token_prefixes_bare_jwt() {
    assert_eq!(
        format_session_token("eyJhbGciOiJ.test.sig"),
        "devin-session-token$eyJhbGciOiJ.test.sig"
    );
    assert_eq!(
        format_session_token("devin-session-token$eyJhbGciOiJ.test.sig"),
        "devin-session-token$eyJhbGciOiJ.test.sig"
    );
    assert_eq!(format_session_token("  plain-token  "), "plain-token");
}

#[test]
fn provider_specific_carries_device_seed() {
    let provider = DevinOAuthProvider::new();
    let token = TokenResponse {
        access_token: "devin-session-token$x".into(),
        token_type: "Bearer".into(),
        expires_in: None,
        refresh_token: None,
        scope: None,
        id_token: None,
    };
    let meta = provider
        .provider_specific_from_token(&token)
        .expect("device_seed meta");
    let parsed: serde_json::Value = serde_json::from_str(&meta).unwrap();
    let seed = parsed["device_seed"].as_str().unwrap();
    assert_eq!(seed.len(), 64);
    assert!(seed.chars().all(|c| c.is_ascii_hexdigit()));
}

#[test]
fn email_from_prefixed_session_token() {
    let payload = serde_json::json!({ "email": "dev@example.com" }).to_string();
    let jwt = format!(
        "e30.{}.sig",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(payload)
    );
    let token = TokenResponse {
        access_token: format!("devin-session-token${jwt}"),
        token_type: "Bearer".into(),
        expires_in: None,
        refresh_token: None,
        scope: None,
        id_token: None,
    };
    let provider = DevinOAuthProvider::new();
    assert_eq!(
        provider.email_from_token(&token).as_deref(),
        Some("dev@example.com")
    );
}

#[test]
fn refresh_and_device_flows_are_rejected() {
    let provider = DevinOAuthProvider::new();
    assert_eq!(provider.flow(), OAuthFlow::AuthorizationCodePkce);
    assert_eq!(provider.name(), "devin");
    // Permanent session tokens: no deadline is recorded for them.
    assert!(!provider.access_tokens_expire());
}
