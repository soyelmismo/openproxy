use super::*;

#[test]
fn redacts_every_credential_family() {
    let cases: &[(&str, &str)] = &[
        ("bad key sk-abcdefghijklmnopqrst", "bad key sk-[REDACTED]"),
        (
            "leak op_live_abcdefghijklmnopqrst",
            "leak op_live_[REDACTED]",
        ),
        (
            "x-api-key: sk-abcdefghijklmnopqrst",
            "x-api-key: [REDACTED]",
        ),
        (
            "api-key: 32chars0000000000000000000000",
            "api-key: [REDACTED]",
        ),
        (
            "Authorization: Bearer eyJhbGciOi.eyJzdWIiOi.c2ln",
            "Authorization: Bearer [REDACTED]",
        ),
        (
            "token Bearer eyJhbGciOiJIUzI1NiJ9.payload.sig expired",
            "token Bearer [REDACTED] expired",
        ),
        (
            "quota check failed for AIzaSyA1234567890abcdefghijklmnopqrstuv",
            "quota check failed for AIza…[REDACTED]",
        ),
    ];
    for (input, expected) in cases {
        assert_eq!(&redact_secrets(input), expected, "input: {input}");
    }
}

#[test]
fn redacts_jwt_access_tokens_whole() {
    let jwt = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIn0.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c";
    let out = redact_secrets(&format!("OAuth refresh failed: token {jwt} expired"));
    assert!(
        !out.contains(".SflKxw"),
        "whole token must be redacted: {out}"
    );
    assert!(out.contains("[REDACTED]"), "must carry the marker: {out}");
}

#[test]
fn does_not_redact_prose() {
    let prose = "the Bearer tokens are rotated every hour by the scheduler";
    assert_eq!(redact_secrets(prose), prose);
}

#[test]
fn truncates_on_utf8_boundary() {
    let long = "á".repeat(3000);
    let out = sanitize_error_message(&long);
    assert!(out.len() <= SANITIZED_MESSAGE_MAX_BYTES + 14);
    assert!(out.ends_with("...[truncated]"));
    assert!(out.chars().all(|c| c == 'á' || c.is_ascii()));
}

#[test]
fn redacts_url_userinfo_with_and_without_password() {
    let cases: &[(&str, &str)] = &[
        (
            "proxy http://user:secret@proxy.example.com:8080/path failed",
            "proxy http://[REDACTED]@proxy.example.com:8080/path failed",
        ),
        (
            "proxy socks4://user@host:1080 failed",
            "proxy socks4://[REDACTED]@host:1080 failed",
        ),
        (
            "upstream https://token@host/path failed",
            "upstream https://[REDACTED]@host/path failed",
        ),
        (
            "socks5h://u:p@127.0.0.1:1080",
            "socks5h://[REDACTED]@127.0.0.1:1080",
        ),
    ];
    for (input, expected) in cases {
        assert_eq!(&redact_secrets(input), expected, "input: {input}");
    }
}
