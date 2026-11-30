define_jump_map! {
    /// Lookup provider endpoint path by name
    pub fn provider_path(name: &str) -> Option<&'static str> {
        "openai" => "/v1/chat/completions",
        "anthropic" => "/v1/messages",
        "gemini" => "/v1beta/models",
    }
}

define_jump_map! {
    /// Categorize HTTP status code with default fallback
    pub const fn status_group(code: u16) -> &'static str {
        200..=299 => "2xx",
        400..=499 => "4xx",
        500..=599 => "5xx",
        _ => "other",
    }
}

define_jump_map! {
    /// Check for known success codes in const fn
    pub const fn is_known_success(code: u16) -> Option<&'static str> {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
    }
}

#[test]
fn test_define_jump_map_lookup() {
    assert_eq!(provider_path("openai"), Some("/v1/chat/completions"));
    assert_eq!(provider_path("anthropic"), Some("/v1/messages"));
    assert_eq!(provider_path("gemini"), Some("/v1beta/models"));
    assert_eq!(provider_path("unknown"), None);

    const STATUS_OK: &str = status_group(200);
    assert_eq!(STATUS_OK, "2xx");
    assert_eq!(status_group(404), "4xx");
    assert_eq!(status_group(503), "5xx");
    assert_eq!(status_group(101), "other");

    const OK_MSG: Option<&str> = is_known_success(200);
    assert_eq!(OK_MSG, Some("OK"));
    assert_eq!(is_known_success(201), Some("Created"));
    assert_eq!(is_known_success(500), None);
}
