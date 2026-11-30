use super::*;

#[test]
fn test_upstream_error_class_default() {
    assert_eq!(UpstreamErrorClass::default(), UpstreamErrorClass::Generic);
}

#[test]
fn test_upstream_error_class_is_hard_skip() {
    assert!(!UpstreamErrorClass::Generic.is_hard_skip());
    assert!(UpstreamErrorClass::ValidationRequired.is_hard_skip());
    assert!(UpstreamErrorClass::PermissionDenied.is_hard_skip());
    assert!(UpstreamErrorClass::ResourceExhausted.is_hard_skip());
    assert!(UpstreamErrorClass::MalformedToolCall.is_hard_skip());
    assert!(UpstreamErrorClass::InvalidPayload.is_hard_skip());
    assert!(UpstreamErrorClass::FingerprintGate.is_hard_skip());
}

#[test]
fn test_upstream_error_class_display() {
    assert_eq!(UpstreamErrorClass::Generic.to_string(), "generic");
    assert_eq!(
        UpstreamErrorClass::ValidationRequired.to_string(),
        "validation_required"
    );
    assert_eq!(
        UpstreamErrorClass::PermissionDenied.to_string(),
        "permission_denied"
    );
    assert_eq!(
        UpstreamErrorClass::ResourceExhausted.to_string(),
        "resource_exhausted"
    );
    assert_eq!(
        UpstreamErrorClass::MalformedToolCall.to_string(),
        "malformed_tool_call"
    );
    assert_eq!(
        UpstreamErrorClass::InvalidPayload.to_string(),
        "invalid_payload"
    );
    assert_eq!(
        UpstreamErrorClass::FingerprintGate.to_string(),
        "fingerprint_gate"
    );
}
