use super::*;

#[test]
fn code_verifier_is_url_safe() {
    let v = generate_code_verifier();
    assert!(v.len() >= 43);
    assert!(v.len() <= 128);
    assert!(
        v.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    );
}

#[test]
fn code_challenge_deterministic() {
    let verifier = "test-verifier-string";
    assert_eq!(code_challenge_s256(verifier), code_challenge_s256(verifier));
}

#[test]
fn urlencoded_body_escapes_values() {
    let body = urlencoded_body(&[("scope", "openid email"), ("redirect_uri", "http://x/cb")]);
    assert_eq!(
        std::str::from_utf8(&body).unwrap(),
        "scope=openid%20email&redirect_uri=http%3A%2F%2Fx%2Fcb"
    );
}

#[tokio::test]
async fn generic_pkce_authorize_url_includes_extra_params() {
    let p = GenericOAuthProvider::new(OAuthSpec {
        id: "example",
        flow: OAuthFlow::AuthorizationCodePkce,
        authorize_url: Some("https://auth.example/authorize"),
        token_url: "https://auth.example/token",
        device_authorization_url: None,
        client_id_env: None,
        client_id_default: "client-1",
        client_secret_env: None,
        client_secret_default: None,
        scopes: &["openid", "email"],
        auth_extra_params: &[("prompt", "login")],
        request_encoding: OAuthRequestEncoding::FormUrlEncoded,
        user_agent: None,
    });

    let (url, verifier, challenge, state) = p.build_auth_url("http://localhost/cb").await.unwrap();
    assert!(!verifier.is_empty());
    assert_eq!(challenge, code_challenge_s256(&verifier));
    assert!(url.starts_with("https://auth.example/authorize?"));
    assert!(url.contains("client_id=client-1"));
    assert!(url.contains("scope=openid%20email"));
    assert!(url.contains("prompt=login"));
    assert!(url.contains("code_challenge_method=S256"));
    assert!(url.contains("state="));
    assert!(!state.is_empty());
}

static ENV_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct EnvVarGuard {
    key: &'static str,
    prev: Option<std::ffi::OsString>,
}

impl EnvVarGuard {
    fn set(key: &'static str, val: &str) -> Self {
        let prev = std::env::var_os(key);
        unsafe { std::env::set_var(key, val) };
        Self { key, prev }
    }

    fn remove(key: &'static str) -> Self {
        let prev = std::env::var_os(key);
        unsafe { std::env::remove_var(key) };
        Self { key, prev }
    }
}

impl Drop for EnvVarGuard {
    fn drop(&mut self) {
        match &self.prev {
            Some(v) => unsafe { std::env::set_var(self.key, v) },
            None => unsafe { std::env::remove_var(self.key) },
        }
    }
}

#[test]
fn test_parse_antigravity_multi_client_matching_key() {
    let _lock = ENV_TEST_LOCK.lock().unwrap();
    let _clients = EnvVarGuard::set(
        "ANTIGRAVITY_OAUTH_CLIENTS",
        "enterprise|id-ent|sec-ent;team|id-team|sec-team",
    );
    let _key = EnvVarGuard::set("ANTIGRAVITY_OAUTH_CLIENT_KEY", "team");

    let res = parse_antigravity_multi_client();
    assert_eq!(res, Some(("id-team".to_string(), "sec-team".to_string())));
}

#[test]
fn test_parse_antigravity_multi_client_fallback_first() {
    let _lock = ENV_TEST_LOCK.lock().unwrap();
    let _clients = EnvVarGuard::set(
        "ANTIGRAVITY_OAUTH_CLIENTS",
        "custom1|id-c1|sec-c1;custom2|id-c2|sec-c2",
    );
    let _key = EnvVarGuard::remove("ANTIGRAVITY_OAUTH_CLIENT_KEY");

    let res = parse_antigravity_multi_client();
    assert_eq!(res, Some(("id-c1".to_string(), "sec-c1".to_string())));
}

#[test]
fn test_antigravity_client_resolution_empty_env_fallback() {
    let _lock = ENV_TEST_LOCK.lock().unwrap();
    let _primary = EnvVarGuard::set("OPENPROXY_ANTIGRAVITY_CLIENT_ID", "  ");
    let _secondary = EnvVarGuard::set("ANTIGRAVITY_OAUTH_CLIENT_ID", "resolved-id");
    let _primary_sec = EnvVarGuard::set("OPENPROXY_ANTIGRAVITY_CLIENT_SECRET", "");
    let _secondary_sec = EnvVarGuard::set("ANTIGRAVITY_OAUTH_CLIENT_SECRET", "resolved-sec");

    let spec = OAuthSpec {
        id: "antigravity",
        flow: OAuthFlow::AuthorizationCode,
        authorize_url: None,
        token_url: "https://auth.example/token",
        device_authorization_url: None,
        client_id_env: Some("OPENPROXY_ANTIGRAVITY_CLIENT_ID"),
        client_id_default: "default-id",
        client_secret_env: Some("OPENPROXY_ANTIGRAVITY_CLIENT_SECRET"),
        client_secret_default: Some("default-sec"),
        scopes: &[],
        auth_extra_params: &[],
        request_encoding: OAuthRequestEncoding::FormUrlEncoded,
        user_agent: None,
    };

    assert_eq!(spec.client_id().unwrap(), "resolved-id");
    assert_eq!(spec.client_secret().unwrap(), "resolved-sec");
}
