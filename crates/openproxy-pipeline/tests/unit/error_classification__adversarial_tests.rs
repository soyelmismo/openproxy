use super::*;

#[test]
fn adv_large_body_with_marker_inside_json() {
    // Substring matching must find a marker buried in a ~1MB JSON body.
    let mut body = String::from(r#"{"data":""#);
    for _ in 0..100_000 {
        body.push_str("abcdefghij");
    }
    body.push_str(r#"","error":"VALIDATION_REQUIRED"}"#);
    assert_eq!(
        classify_upstream_error(403, &body),
        UpstreamErrorClass::ValidationRequired,
        "must find marker in large body"
    );
}

#[test]
fn adv_validation_required_with_wrong_status_500() {
    // Classification is status-gated: a 500 never matches, marker or not.
    assert_eq!(
        classify_upstream_error(500, r#"{"error":"VALIDATION_REQUIRED"}"#),
        UpstreamErrorClass::Generic
    );
}

#[test]
fn adv_permission_denied_with_wrong_status_500() {
    assert_eq!(
        classify_upstream_error(500, "PERMISSION_DENIED"),
        UpstreamErrorClass::Generic
    );
}

#[test]
fn adv_resource_exhausted_with_wrong_status_500() {
    assert_eq!(
        classify_upstream_error(500, "RESOURCE_EXHAUSTED"),
        UpstreamErrorClass::Generic
    );
}

#[test]
fn adv_malformed_tool_call_marker_with_status_403() {
    // The 2013 marker is gated to status 400.
    assert_eq!(
        classify_upstream_error(403, "code 2013 error"),
        UpstreamErrorClass::Generic
    );
}

#[test]
fn adv_empty_body_all_statuses() {
    for status in [400, 403, 429, 500, 503] {
        assert_eq!(
            classify_upstream_error(status, ""),
            UpstreamErrorClass::Generic,
            "empty body must be Generic for status {status}"
        );
    }
}

#[test]
fn adv_400_body_with_both_2013_and_permission_denied() {
    // The 400 branch is checked first.
    assert_eq!(
        classify_upstream_error(400, r#"{"error":"2013 PERMISSION_DENIED"}"#,),
        UpstreamErrorClass::MalformedToolCall
    );
}

#[test]
fn adv_403_body_with_validation_and_permission_denied() {
    // The 403 branch is checked first.
    assert_eq!(
        classify_upstream_error(
            403,
            r#"{"error":"VALIDATION_REQUIRED","detail":"PERMISSION_DENIED"}"#,
        ),
        UpstreamErrorClass::ValidationRequired
    );
}

#[test]
fn adv_body_with_null_bytes() {
    let body = "VALIDATION_REQUIRED\u{0000}\n";
    assert_eq!(
        classify_upstream_error(403, body),
        UpstreamErrorClass::ValidationRequired
    );
}

#[test]
fn adv_body_with_control_characters() {
    let body = "PERMISSION_DENIED\u{0003}\u{0004}";
    assert_eq!(
        classify_upstream_error(403, body),
        UpstreamErrorClass::PermissionDenied
    );
}

#[test]
fn adv_503_html_body_is_generic() {
    let body = "<html><body><h1>503 Service Unavailable</h1></body></html>";
    assert_eq!(
        classify_upstream_error(503, body),
        UpstreamErrorClass::Generic
    );
}

#[test]
fn adv_403_body_with_json_array_of_error_strings() {
    let body = r#"["VALIDATION_REQUIRED", "PERMISSION_DENIED"]"#;
    assert_eq!(
        classify_upstream_error(403, body),
        UpstreamErrorClass::ValidationRequired
    );
}

#[test]
fn adv_is_hard_skip_default_upstream_error_is_false() {
    // is_hard_skip_error re-runs classification on the body, so a matching
    // marker overrides the constructor default of false.
    let err = CoreError::upstream_error(403, "p", "m", "VALIDATION_REQUIRED", false);
    assert!(is_hard_skip_error(&err));
}

#[test]
fn adv_is_hard_skip_explicitly_set_true() {
    let err = CoreError::upstream_error_with_skip(403, "p", "m", "anything", false, true);
    assert!(is_hard_skip_error(&err));
}

#[test]
fn adv_timeout_error_not_hard_skip() {
    let err = CoreError::UpstreamTimeout {
        phase: "headers".to_string(),
        ms: 5000,
    };
    assert!(!is_hard_skip_error(&err));
}

#[test]
fn adv_connection_error_not_hard_skip() {
    let err = CoreError::UpstreamConnection("refused".into());
    assert!(!is_hard_skip_error(&err));
}

#[test]
fn adv_unicode_body_ascii_marker_still_matches() {
    let body = "\u{1F600}\u{1F4A5} some VALIDATION_REQUIRED here";
    assert_eq!(
        classify_upstream_error(403, body),
        UpstreamErrorClass::ValidationRequired
    );
}

#[test]
fn adv_400_text_marker_function_name_empty() {
    assert_eq!(
        classify_upstream_error(400, "function name or parameters is empty"),
        UpstreamErrorClass::MalformedToolCall
    );
}

#[test]
fn adv_400_text_marker_in_json_error_envelope() {
    let body = r#"{"error":{"message":"function name or parameters is empty","code":400}}"#;
    assert_eq!(
        classify_upstream_error(400, body),
        UpstreamErrorClass::MalformedToolCall
    );
}

#[test]
fn adv_all_variants_hard_skip_correctness() {
    assert!(UpstreamErrorClass::ValidationRequired.is_hard_skip());
    assert!(UpstreamErrorClass::PermissionDenied.is_hard_skip());
    assert!(UpstreamErrorClass::ResourceExhausted.is_hard_skip());
    assert!(UpstreamErrorClass::MalformedToolCall.is_hard_skip());
    assert!(!UpstreamErrorClass::Generic.is_hard_skip());
}

#[test]
fn test_codebuddy_error_classification() {
    for code in ["6000", "6001", "6005", "6008"] {
        let body = format!(r#"{{"code": {code}, "message": "rate limited"}}"#);
        assert_eq!(
            classify_upstream_error(429, &body),
            UpstreamErrorClass::ResourceExhausted
        );
    }

    let body_14014 = r#"{"code": 14014, "message": "UsageLimitEnterpriseExhausted"}"#;
    assert_eq!(
        classify_upstream_error(400, body_14014),
        UpstreamErrorClass::ResourceExhausted
    );

    let body_14018 = r#"{"code": 14018, "message": "UsageLimitUserExhausted"}"#;
    assert_eq!(
        classify_upstream_error(403, body_14018),
        UpstreamErrorClass::ResourceExhausted
    );

    let body_auth = r#"{"code": 14015, "message": "license expired"}"#;
    assert_eq!(
        classify_upstream_error(401, body_auth),
        UpstreamErrorClass::PermissionDenied
    );

    // JSON-RPC shell: outer code -32603, inner business code 11115.
    let body_nested =
        r#"{"status": 400, "error": {"code": -32603, "data": {"code": 11115, "statusCode": 400}}}"#;
    assert_eq!(
        classify_upstream_error(400, body_nested),
        UpstreamErrorClass::InvalidPayload
    );
}

#[test]
fn test_no_false_positive_on_unrelated_numbers() {
    // `body.contains("6000")` would read this token limit as a CodeBuddy
    // rate-limit code and trip the circuit breaker, so the code must be
    // parsed out of the envelope rather than substring-matched.
    let body = r#"{"error":{"message":"Invalid parameter: max_tokens 6000 exceeds maximum allowable value","code":400}}"#;
    assert_ne!(
        classify_upstream_error(400, body),
        UpstreamErrorClass::ResourceExhausted
    );
    assert_eq!(
        classify_upstream_error(400, body),
        UpstreamErrorClass::Generic
    );

    let body_invalid_val =
        r#"{"error":{"message":"Invalid value for max_tokens: 6000","code":400}}"#;
    assert_eq!(
        classify_upstream_error(400, body_invalid_val),
        UpstreamErrorClass::InvalidPayload
    );
}
