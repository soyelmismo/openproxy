use super::*;

#[test]
fn classification_403_validation_required() {
    assert_eq!(
        classify_upstream_error(403, r#"{"error":"VALIDATION_REQUIRED"}"#),
        UpstreamErrorClass::ValidationRequired
    );
}

#[test]
fn classification_429_resource_exhausted() {
    assert_eq!(
        classify_upstream_error(429, r#"{"reason":"RESOURCE_EXHAUSTED"}"#),
        UpstreamErrorClass::ResourceExhausted
    );
}

#[test]
fn classification_404_fingerprint_gate() {
    assert_eq!(
        classify_upstream_error(
            404,
            r#"{"error":{"code":404,"message":"Requested entity was not found."}}"#,
        ),
        UpstreamErrorClass::FingerprintGate
    );
    // 404 with a different body stays generic.
    assert_eq!(
        classify_upstream_error(404, r#"{"error":{"message":"model not found"}}"#),
        UpstreamErrorClass::Generic
    );
}

#[test]
fn classification_400_2013() {
    assert_eq!(
        classify_upstream_error(
            400,
            r#"{"error":{"code":2013,"message":"function name or parameters is empty"}}"#,
        ),
        UpstreamErrorClass::MalformedToolCall
    );
}

#[test]
fn classification_400_text_marker_only() {
    assert_eq!(
        classify_upstream_error(400, "function name or parameters is empty"),
        UpstreamErrorClass::MalformedToolCall
    );
}

#[test]
fn classification_403_permission_denied() {
    assert_eq!(
        classify_upstream_error(403, "PERMISSION_DENIED"),
        UpstreamErrorClass::PermissionDenied
    );
    assert_eq!(
        classify_upstream_error(403, "API_KEY_INVALID"),
        UpstreamErrorClass::PermissionDenied
    );
}

#[test]
fn classification_500_generic() {
    assert_eq!(
        classify_upstream_error(500, "upstream down"),
        UpstreamErrorClass::Generic
    );
}

#[test]
fn classification_empty_body_403_is_generic() {
    assert_eq!(
        classify_upstream_error(403, ""),
        UpstreamErrorClass::Generic
    );
}

#[test]
fn classification_400_invalid_payload() {
    assert_eq!(
        classify_upstream_error(
            400,
            r#"{"error":{"code":400,"message":"Invalid value at 'contents[0].parts[1].inline_data.data' (TYPE_BYTES), Base64 decoding failed"}}"#,
        ),
        UpstreamErrorClass::InvalidPayload
    );
    assert_eq!(
        classify_upstream_error(
            400,
            r#"{"error":{"message":"Input required: specify \"prompt\" or \"messages\"","code":400},"user_id":"org_123"}"#,
        ),
        UpstreamErrorClass::InvalidPayload
    );
    assert_eq!(
        classify_upstream_error(400, "Extra data: line 1 column 7186 (char 7185)"),
        UpstreamErrorClass::InvalidPayload
    );
    assert_eq!(
        classify_upstream_error(
            400,
            "Unterminated string starting at: line 1 column 13 (char 12)"
        ),
        UpstreamErrorClass::InvalidPayload
    );
    assert_eq!(
        classify_upstream_error(
            400,
            r#"{"message":"Validation: `messages[32].tool_calls[0].function.arguments` must be a valid JSON object string: trailing characters at line 1 column 7186","type":"Bad Request","code":400}"#
        ),
        UpstreamErrorClass::InvalidPayload
    );
    assert_eq!(
        classify_upstream_error(
            400,
            r#"{"error":{"message":"Error from provider (Console): arguments must be valid JSON","type":"invalid_request_error"}}"#
        ),
        UpstreamErrorClass::InvalidPayload
    );
    assert_eq!(
        classify_upstream_error(
            400,
            r#"{"error":{"message":"The input you provided is invalid","type":"input_invalid"}}"#
        ),
        UpstreamErrorClass::InvalidPayload
    );
    assert_eq!(
        classify_upstream_error(
            400,
            "Expecting ',' delimiter: line 1 column 2386 (char 2385)"
        ),
        UpstreamErrorClass::InvalidPayload
    );
}

#[test]
fn classification_400_masked_upstream_failure() {
    assert_eq!(
        classify_upstream_error(
            400,
            r#"{"type":"error","error":{"type":"api_error","message":"Error from provider (Console): Upstream request failed: Model is unavailable."}}"#,
        ),
        UpstreamErrorClass::ResourceExhausted
    );
    assert_eq!(
        classify_upstream_error(400, "Upstream request failed: Model is unavailable."),
        UpstreamErrorClass::ResourceExhausted
    );
    assert_eq!(
        classify_upstream_error(400, "The requested model is not supported."),
        UpstreamErrorClass::ResourceExhausted
    );
}

#[test]
fn is_hard_skip_class_method() {
    assert!(UpstreamErrorClass::ValidationRequired.is_hard_skip());
    assert!(UpstreamErrorClass::PermissionDenied.is_hard_skip());
    assert!(UpstreamErrorClass::ResourceExhausted.is_hard_skip());
    assert!(UpstreamErrorClass::MalformedToolCall.is_hard_skip());
    assert!(UpstreamErrorClass::InvalidPayload.is_hard_skip());
    assert!(!UpstreamErrorClass::Generic.is_hard_skip());
}

#[test]
fn is_hard_skip_error_pulls_body_out_of_core_error() {
    let err = CoreError::upstream_error_with_skip(
        403,
        "antigravity",
        "gemini-2.5",
        r#"{"error":"VALIDATION_REQUIRED"}"#,
        false,
        true,
    );
    assert!(is_hard_skip_error(&err));
}

#[test]
fn is_hard_skip_error_false_for_500() {
    let err = CoreError::upstream_error(500, "antigravity", "gemini-2.5", "boom", false);
    assert!(!is_hard_skip_error(&err));
}

#[test]
fn is_hard_skip_error_false_for_non_upstream() {
    assert!(!is_hard_skip_error(&CoreError::RateLimited {
        provider: "p".into(),
        retry_after_ms: 1000,
        is_proxy_rotated: false,
    }));
}

#[test]
fn river_structural_refusals_are_hard_skips() {
    for code in [
        "sharing_required",
        "terms_required",
        "not_allowed",
        "blocked",
        "staff_check_failed",
    ] {
        let body = format!(r#"{{"error":{{"code":"{code}","retryable":false}}}}"#);
        assert_eq!(
            classify_upstream_error_for_provider(Some("river-pilot"), 403, &body),
            UpstreamErrorClass::PermissionDenied,
            "{code}"
        );
    }
    assert_eq!(
        classify_upstream_error_for_provider(
            Some("river-pilot"),
            429,
            r#"{"error":{"code":"quota_exhausted"}}"#,
        ),
        UpstreamErrorClass::ResourceExhausted
    );
    assert_eq!(
        classify_upstream_error_for_provider(
            Some("river-pilot"),
            429,
            r#"{"error":{"code":"capacity_busy"}}"#,
        ),
        UpstreamErrorClass::Generic
    );
}

#[test]
fn river_codes_are_scoped_to_river_provider() {
    // Regression: same JSON shape from another provider must not be hijacked.
    for body in [
        r#"{"error":{"code":"blocked"}}"#,
        r#"{"error":{"code":"quota_exhausted"}}"#,
        r#"{"error":{"code":"staff_check_failed"}}"#,
    ] {
        assert_eq!(
            classify_upstream_error_for_provider(None, 403, body),
            UpstreamErrorClass::Generic,
            "provider None must not match river: {body}"
        );
        assert_eq!(
            classify_upstream_error_for_provider(Some("zai"), 403, body),
            UpstreamErrorClass::Generic,
            "zai must not match river: {body}"
        );
        assert!(!classify_upstream_error_for_provider(Some("zai"), 429, body).is_hard_skip());
        assert_eq!(
            classify_upstream_error(403, body),
            UpstreamErrorClass::Generic
        );
    }
}

#[test]
fn river_provider_match_is_case_insensitive() {
    let body = r#"{"error":{"code":"blocked"}}"#;
    assert_eq!(
        classify_upstream_error_for_provider(Some("River-Pilot"), 403, body),
        UpstreamErrorClass::PermissionDenied
    );
    assert_eq!(
        classify_upstream_error_for_provider(Some("RIVER-PILOT"), 403, body),
        UpstreamErrorClass::PermissionDenied
    );
}

#[test]
fn river_codes_are_status_gated() {
    // 500 with a river code stays Generic (no hard skip).
    assert_eq!(
        classify_upstream_error_for_provider(Some("river-pilot"), 500, r#"{"error":{"code":"blocked"}}"#,),
        UpstreamErrorClass::Generic
    );
    assert_eq!(
        classify_upstream_error_for_provider(
            Some("river-pilot"),
            503,
            r#"{"error":{"code":"quota_exhausted"}}"#,
        ),
        UpstreamErrorClass::Generic
    );
    // 400 with a request-shape problem is claimed by the request branch first.
    assert_eq!(
        classify_upstream_error_for_provider(
            Some("river-pilot"),
            400,
            r#"{"error":{"code":"blocked","message":"Invalid value for max_tokens"}}"#,
        ),
        UpstreamErrorClass::InvalidPayload
    );
    // 400 with just a river code still classifies.
    assert_eq!(
        classify_upstream_error_for_provider(
            Some("river-pilot"),
            400,
            r#"{"error":{"code":"sharing_required"}}"#,
        ),
        UpstreamErrorClass::PermissionDenied
    );
}

#[test]
fn is_hard_skip_error_uses_provider_from_core_error() {
    let river =
        CoreError::upstream_error(403, "river-pilot", "m", r#"{"error":{"code":"blocked"}}"#, false);
    assert!(is_hard_skip_error(&river));
    let zai = CoreError::upstream_error(403, "zai", "m", r#"{"error":{"code":"blocked"}}"#, false);
    assert!(!is_hard_skip_error(&zai));
}
