use super::*;

#[test]
fn test_claude_code_spoofer_headers() {
    let _guard = CLAUDE_CODE_TEST_LOCK.lock().unwrap();
    reset_dynamic_claude_code_overrides();

    let spoofer = ClaudeCodeSpoofer::with_session_id("fixed-session-123");
    let headers = spoofer.headers();

    let get = |k: &str| {
        headers
            .iter()
            .find(|(hk, _)| hk.eq_ignore_ascii_case(k))
            .map(|(_, v)| v.as_str())
    };

    assert_eq!(get("User-Agent"), Some(DEFAULT_CLAUDE_CODE_UA));
    assert_eq!(get("X-App"), Some("cli"));
    assert_eq!(
        get("Anthropic-Version"),
        Some(DEFAULT_CLAUDE_CODE_ANTHROPIC_VERSION)
    );
    assert_eq!(
        get("Anthropic-Dangerous-Direct-Browser-Access"),
        Some("true")
    );
    assert_eq!(get("Anthropic-Beta"), Some(DEFAULT_CLAUDE_CODE_BETA));
    assert_eq!(get("X-Stainless-Retry-Count"), Some("0"));
    assert_eq!(get("X-Stainless-Runtime"), Some("node"));
    assert_eq!(get("X-Stainless-Lang"), Some("js"));
    assert_eq!(get("X-Stainless-Timeout"), Some("600"));
    assert_eq!(
        get("X-Stainless-Runtime-Version"),
        Some(DEFAULT_CLAUDE_CODE_RUNTIME_VERSION)
    );
    assert_eq!(
        get("X-Stainless-Package-Version"),
        Some(DEFAULT_CLAUDE_CODE_PACKAGE_VERSION)
    );
    assert_eq!(get("X-Claude-Code-Session-Id"), Some("fixed-session-123"));
    assert!(get("x-client-request-id").is_some());
}

#[test]
fn test_claude_code_dynamic_version_and_ua() {
    let _guard = CLAUDE_CODE_TEST_LOCK.lock().unwrap();
    reset_dynamic_claude_code_overrides();

    set_dynamic_claude_code_version("2.1.290");
    assert_eq!(current_claude_code_version(), "2.1.290");
    assert_eq!(
        current_claude_code_ua(),
        "claude-cli/2.1.290 (external, cli)"
    );

    set_dynamic_claude_code_ua("custom-claude-agent/1.0");
    assert_eq!(current_claude_code_ua(), "custom-claude-agent/1.0");

    set_dynamic_claude_code_extra_header("x-custom-test", "val123");

    set_dynamic_claude_code_package_version("0.120.0");
    assert_eq!(current_claude_code_package_version(), "0.120.0");

    set_dynamic_claude_code_runtime_version("v28.0.0");
    assert_eq!(current_claude_code_runtime_version(), "v28.0.0");

    set_dynamic_claude_code_anthropic_version("2024-05-01");
    assert_eq!(current_claude_code_anthropic_version(), "2024-05-01");

    let spoofer = ClaudeCodeSpoofer::new();
    let headers = spoofer.headers();
    let get = |k: &str| {
        headers
            .iter()
            .find(|(hk, _)| hk.eq_ignore_ascii_case(k))
            .map(|(_, v)| v.as_str())
    };

    assert_eq!(get("User-Agent"), Some("custom-claude-agent/1.0"));
    assert_eq!(get("x-custom-test"), Some("val123"));
    assert_eq!(get("X-Stainless-Package-Version"), Some("0.120.0"));
    assert_eq!(get("X-Stainless-Runtime-Version"), Some("v28.0.0"));
    assert_eq!(get("Anthropic-Version"), Some("2024-05-01"));

    reset_dynamic_claude_code_overrides();
    assert_eq!(
        current_claude_code_version(),
        DEFAULT_CLAUDE_CODE_CLI_VERSION
    );
    assert_eq!(
        current_claude_code_package_version(),
        DEFAULT_CLAUDE_CODE_PACKAGE_VERSION
    );
    assert_eq!(
        current_claude_code_runtime_version(),
        DEFAULT_CLAUDE_CODE_RUNTIME_VERSION
    );
    assert_eq!(
        current_claude_code_anthropic_version(),
        DEFAULT_CLAUDE_CODE_ANTHROPIC_VERSION
    );
}
