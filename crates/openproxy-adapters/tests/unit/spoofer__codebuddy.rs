use super::*;

#[test]
fn test_codebuddy_dynamic_ua_override() {
    let _guard = CODEBUDDY_TEST_LOCK.lock().unwrap();
    reset_dynamic_codebuddy_overrides();

    assert_eq!(current_codebuddy_ua(), "CLI/2.168.2 CodeBuddy/2.168.2");

    set_dynamic_codebuddy_ua("CustomCodeBuddyCLI/1.0");
    assert_eq!(current_codebuddy_ua(), "CustomCodeBuddyCLI/1.0");

    let headers = CodeBuddySpoofer.headers();
    let ua = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("user-agent"))
        .map(|(_, v)| v.as_str());
    assert_eq!(ua, Some("CustomCodeBuddyCLI/1.0"));

    reset_dynamic_codebuddy_overrides();
    assert_eq!(current_codebuddy_ua(), "CLI/2.168.2 CodeBuddy/2.168.2");

    unsafe {
        std::env::set_var("OPENPROXY_CODEBUDDY_USER_AGENT", "EnvCodeBuddy/9.9.9");
    }
    assert_eq!(current_codebuddy_ua(), "EnvCodeBuddy/9.9.9");
    unsafe {
        std::env::remove_var("OPENPROXY_CODEBUDDY_USER_AGENT");
    }
    assert_eq!(current_codebuddy_ua(), "CLI/2.168.2 CodeBuddy/2.168.2");
}
