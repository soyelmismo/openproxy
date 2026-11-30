use super::*;

#[test]
fn quota_exceeded_sets_the_retry_after_header() {
    let err = ApiError(CoreError::QuotaExceeded {
        window: "5h".into(),
        spent_usd: 2.0,
        cap_usd: 2.0,
        resets_at: (chrono::Utc::now() + chrono::Duration::seconds(300)).to_rfc3339(),
    });
    let response = err.into_response();
    assert_eq!(response.status().as_u16(), 429);
    let header = response
        .headers()
        .get(axum::http::header::RETRY_AFTER)
        .expect("retry-after")
        .to_str()
        .expect("ascii");
    let secs: u64 = header.parse().expect("numeric retry-after");
    assert!(
        (250..=300).contains(&secs),
        "seconds until reset, got {secs}"
    );
}

#[test]
fn rate_limited_carries_the_upstream_retry_hint() {
    let err = ApiError(CoreError::RateLimited {
        provider: "mock".into(),
        retry_after_ms: 1500,
        is_proxy_rotated: false,
    });
    let response = err.into_response();
    assert_eq!(response.status().as_u16(), 429);
    let header = response
        .headers()
        .get(axum::http::header::RETRY_AFTER)
        .expect("retry-after")
        .to_str()
        .expect("ascii");
    assert_eq!(header, "2", "1500ms rounds up to 2s");
}

#[test]
fn masked_upstream_keeps_the_retry_hint_and_drops_the_detail() {
    let err = ApiError(CoreError::MaskedUpstream {
        status: 429,
        message: "The model is temporarily rate limited. Retry after the indicated delay.".into(),
        retry_after_ms: Some(90_000),
    });
    let message = err.sanitized_message();
    let response = err.into_response();
    assert_eq!(response.status().as_u16(), 429);
    assert_eq!(
        response
            .headers()
            .get(axum::http::header::RETRY_AFTER)
            .expect("retry-after")
            .to_str()
            .expect("ascii"),
        "90"
    );
    assert!(!message.contains("provider"), "{message}");
}

#[test]
fn insufficient_credits_maps_to_402_with_the_buy_hint() {
    let err = ApiError(CoreError::InsufficientCredits { balance_usd: 0.0 });
    let message = err.sanitized_message();
    let response = err.into_response();
    assert_eq!(response.status().as_u16(), 402);
    assert!(message.contains("/checkout"));
}

#[test]
fn truncate_error_message_returns_short_strings_unchanged() {
    let s = "upstream error: status=503 body=Service Unavailable";
    assert_eq!(truncate_error_message(s), s);
}

#[test]
fn truncate_error_message_caps_long_strings() {
    // 1 MiB of garbage simulating a verbose upstream body.
    let huge = "x".repeat(1024 * 1024);
    let out = truncate_error_message(&huge);
    assert!(
        out.len() <= API_ERROR_MESSAGE_MAX + "...[truncated]".len(),
        "output len {} exceeds cap {}",
        out.len(),
        API_ERROR_MESSAGE_MAX + "...[truncated]".len()
    );
    assert!(out.ends_with("...[truncated]"));
}

#[test]
fn truncate_error_message_respects_utf8_boundaries() {
    // Multi-byte chars straddling the cap: the cut must land on a char
    // boundary, never mid code point.
    let mut s = String::new();
    while s.len() < API_ERROR_MESSAGE_MAX + 10 {
        s.push('\u{2603}'); // 3-byte snowman
    }
    let out = truncate_error_message(&s);
    assert!(out.ends_with("...[truncated]"));
    // Round-trip via std::str to verify we did not produce invalid UTF-8.
    assert!(std::str::from_utf8(out.as_bytes()).is_ok());
}

#[test]
fn to_sse_error_frame_openai_format() {
    let err = ApiError(CoreError::Validation(
        "bad key sk-abcdef1234567890abcdef".into(),
    ));
    let frame = err.to_sse_error_frame(openproxy_types::TargetFormat::Openai);
    let frame_str = std::str::from_utf8(&frame).unwrap();

    assert!(frame_str.starts_with("data: "));
    assert!(frame_str.ends_with("\n\n"));
    assert!(!frame_str.contains("sk-abcdef1234567890abcdef"));
    assert!(frame_str.contains("[REDACTED]"));
    assert!(frame_str.contains("\"type\":\"validation\""));
}

#[test]
fn to_sse_error_frame_anthropic_format() {
    let err = ApiError(CoreError::Validation(
        "bad key Authorization: Bearer secret_token_12345".into(),
    ));
    let frame = err.to_sse_error_frame(openproxy_types::TargetFormat::Anthropic);
    let frame_str = std::str::from_utf8(&frame).unwrap();

    assert!(frame_str.starts_with("event: error\ndata: "));
    assert!(frame_str.ends_with("\n\n"));
    assert!(!frame_str.contains("secret_token_12345"));
    assert!(frame_str.contains("[REDACTED]"));
    assert!(frame_str.contains("\"type\":\"error\""));
}

#[test]
fn test_sanitized_message_internal_errors() {
    let err = ApiError(CoreError::Internal("stack trace here".into()));
    assert_eq!(err.sanitized_message(), "Internal server error");

    let err = ApiError(CoreError::Database {
        message: "db timeout".into(),
        source: None,
    });
    assert_eq!(err.sanitized_message(), "Internal server error");

    let err = ApiError(CoreError::Migration {
        version: 1,
        message: "migration failed".into(),
    });
    assert_eq!(err.sanitized_message(), "Internal server error");

    let err = ApiError(CoreError::Config("bad config".into()));
    assert_eq!(err.sanitized_message(), "Internal server error");
}

/// Audit F2: a client-side type error in the JSON body is a `400`
/// (`Validation`), not a `500`, and never leaks serde's exact offsets.
#[test]
fn client_body_parse_error_maps_to_validation_without_offsets() {
    let err: serde_json::Error =
        serde_json::from_str::<openproxy_types::OpenAIRequest>(r#"{"model":null,"messages":[]}"#)
            .expect_err("null model must fail deserialization");
    let api = client_body_parse_error("Invalid request body", &err);
    assert_eq!(api.0.http_status(), 400);
    assert_eq!(api.0.code(), "validation");
    let msg = api.sanitized_message();
    // The Display of `Validation` prefixes "validation: " (product format).
    assert!(msg.starts_with("validation: Invalid request body: invalid type"));
    assert!(!msg.contains("at line"), "no offsets leaked: {msg}");
}
