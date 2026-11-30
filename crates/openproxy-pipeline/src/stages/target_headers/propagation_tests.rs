use super::*;

#[test]
fn explicit_claude_session_survives_provider_header_propagation() {
    let session = "123e4567-e89b-42d3-a456-426614174000";
    let request_headers =
        std::collections::BTreeMap::from([("X-Claude-Code-Session-Id".into(), session.into())]);
    let mut headers = vec![];
    propagate_provider_target_headers(
        &mut headers,
        "claude-code",
        "claude-code",
        &request_headers,
        &openproxy_types::OpenAIRequest::default(),
        None,
    );
    assert_eq!(
        headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case("x-claude-code-session-id"))
            .map(|(_, value)| value.as_str()),
        Some(session),
    );
}

#[test]
fn opencode_headers_drop_credential_shaped_names() {
    let mut headers = vec![("Authorization".into(), "Bearer upstream-secret".into())];
    let req = std::collections::BTreeMap::from([
        ("x-opencode-api-key".into(), "client-key".into()),
        ("x-opencode-token".into(), "client-tok".into()),
        ("x-opencode-auth".into(), "client-auth".into()),
        ("x-opencode-secret".into(), "client-sec".into()),
        ("x-opencode-custom-flag".into(), "ok".into()),
    ]);
    propagate_opencode_headers(
        &mut headers,
        &req,
        &openproxy_types::OpenAIRequest::default(),
    );
    for bad in [
        "x-opencode-api-key",
        "x-opencode-token",
        "x-opencode-auth",
        "x-opencode-secret",
    ] {
        assert!(
            !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case(bad)),
            "{bad} leaked"
        );
    }
    assert!(
        headers
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("x-opencode-custom-flag") && v == "ok")
    );
}
