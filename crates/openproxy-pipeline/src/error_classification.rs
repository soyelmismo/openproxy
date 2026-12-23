//! Classify upstream error bodies into account fault vs. request fault, so the
//! circuit breaker does not trip on request-shaped errors.
//!
//! Rationale in `docs/specs/antigravity-gaps-p2.md` §2. The enum lives in
//! `openproxy-types` so `CoreError::UpstreamError` can embed it; this module
//! holds the classification policy.

pub use openproxy_types::UpstreamErrorClass;

use openproxy_types::CoreError;

#[must_use]
pub fn classify_upstream_error(status: u16, body: &str) -> UpstreamErrorClass {
    // CodeBuddy business error codes take priority over the text markers.
    if let Some(code) = openproxy_adapters::adapters::codebuddy::parse_codebuddy_error_code(body)
        && let Some(cb_err) =
            openproxy_adapters::adapters::codebuddy::CodeBuddyErrorCode::from_code(code)
    {
        let class = cb_err.to_upstream_error_class();
        if class != UpstreamErrorClass::Generic {
            return class;
        }
    }

    if body.contains("UsageLimitEnterpriseExhausted")
        || body.contains("UsageLimitUserExhausted")
        || body.contains("UsageLimitExceeded")
    {
        return UpstreamErrorClass::ResourceExhausted;
    }
    if body.contains("UsageLimitLicenseExpired")
        || body.contains("UsageLimitEnterpriseNotActivated")
        || body.contains("UsageLimitUserNotActivated")
    {
        return UpstreamErrorClass::PermissionDenied;
    }

    // Google CloudCode fingerprint gate (Antigravity-Manager 9b82fb7e): a 404
    // "Requested entity was not found" on Argon-class models means the egress
    // hub signature is outdated. Rotating accounts cannot fix it — every
    // account egresses the same fingerprint; update it instead of hammering.
    if status == 404 && body.contains("Requested entity was not found") {
        return UpstreamErrorClass::FingerprintGate;
    }

    if status == 400 {
        if body.contains("2013") || body.contains("function name or parameters is empty") {
            return UpstreamErrorClass::MalformedToolCall;
        }
        let lower = body.to_ascii_lowercase();
        if lower.contains("model is unavailable")
            || lower.contains("upstream request failed")
            || lower.contains("is not supported")
        {
            return UpstreamErrorClass::ResourceExhausted;
        }
        if !body.is_empty()
            && (lower.contains("base64")
                || lower.contains("input_invalid")
                || lower.contains("invalid value")
                || lower.contains("invalid_request_error")
                || lower.contains("invalid_argument")
                || lower.contains("malformed")
                || lower.contains("decoding failed")
                || lower.contains("input required")
                || lower.contains("extra data:")
                || lower.contains("unterminated string")
                || lower.contains("expecting ',' delimiter")
                || lower.contains("expecting value")
                || lower.contains("must be valid json")
                || lower.contains("must be a valid json")
                || lower.contains("validation:")
                || lower.contains("invalid json")
                || lower.contains("jsondecodeerror"))
        {
            return UpstreamErrorClass::InvalidPayload;
        }
    }
    if status == 403 {
        if body.contains("VALIDATION_REQUIRED") {
            return UpstreamErrorClass::ValidationRequired;
        }
        if body.contains("PERMISSION_DENIED") || body.contains("API_KEY_INVALID") {
            return UpstreamErrorClass::PermissionDenied;
        }
    }
    if status == 429 && body.contains("RESOURCE_EXHAUSTED") {
        return UpstreamErrorClass::ResourceExhausted;
    }
    UpstreamErrorClass::Generic
}

#[must_use]
pub fn is_hard_skip_error(err: &CoreError) -> bool {
    if let CoreError::UpstreamError {
        status,
        body,
        is_hard_skip,
        ..
    } = err
    {
        if *is_hard_skip {
            return true;
        }
        classify_upstream_error(*status, body).is_hard_skip()
    } else {
        false
    }
}

#[cfg(test)]
#[path = "../tests/unit/error_classification.rs"]
mod tests;

#[cfg(test)]
#[path = "../tests/unit/error_classification__adversarial_tests.rs"]
mod adversarial_tests;
