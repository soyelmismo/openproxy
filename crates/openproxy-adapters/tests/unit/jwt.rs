use super::*;

fn jwt(claims: &serde_json::Value) -> String {
    let header =
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","typ":"JWT"}"#);
    let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(serde_json::to_vec(claims).expect("claims serialize"));
    format!("{header}.{payload}.c2ln")
}

#[test]
fn reads_string_and_numeric_claims() {
    let token = jwt(&serde_json::json!({"sub": "user-1", "exp": 1_792_998_934_i64}));
    assert_eq!(claim_str(&token, "sub").as_deref(), Some("user-1"));
    assert_eq!(claim_i64(&token, "exp"), Some(1_792_998_934));
}

#[test]
fn numeric_claims_given_as_strings_still_parse() {
    let token = jwt(&serde_json::json!({"exp": "1792998934"}));
    assert_eq!(claim_i64(&token, "exp"), Some(1_792_998_934));
}

#[test]
fn empty_string_claim_is_absent() {
    let token = jwt(&serde_json::json!({"sub": ""}));
    assert_eq!(claim_str(&token, "sub"), None);
}

#[test]
fn opaque_tokens_yield_no_claims() {
    assert_eq!(claim_i64("rt_ljcqkopaque", "exp"), None);
    assert_eq!(claim_str("not-a-jwt", "sub"), None);
    assert_eq!(claim_str("", "sub"), None);
    assert_eq!(exp_timestamp("sk-nous-abc.def"), None);
}

#[test]
fn padded_base64url_payload_is_accepted() {
    // A payload whose base64url encoding carries `=` padding must not be
    // rejected just because the issuer padded it.
    let claims = serde_json::json!({"sub": "padded", "exp": 1_700_000_000_i64});
    let mut body = serde_json::to_vec(&claims).expect("claims serialize");
    let payload = loop {
        let encoded = base64::engine::general_purpose::URL_SAFE.encode(&body);
        if encoded.contains('=') {
            break encoded;
        }
        // Trailing whitespace keeps the JSON valid while changing the
        // encoding length, so the fixture stays padded across formatters.
        body.push(b' ');
    };
    let token = format!("h.{payload}.c2ln");
    assert_eq!(claim_str(&token, "sub").as_deref(), Some("padded"));
}

#[test]
fn exp_claim_is_the_deadline() {
    let token = jwt(&serde_json::json!({"exp": 1_792_998_934_i64}));
    assert_eq!(exp_rfc3339(&token).as_deref(), Some("2026-10-26T07:15:34Z"));
}

#[test]
fn jwt_exp_wins_over_expires_in() {
    let token = jwt(&serde_json::json!({"exp": 1_792_998_934_i64}));
    // A wildly wrong expires_in must not override the issuer's own instant.
    assert_eq!(
        expires_at_for_token(Some(1), &token).as_deref(),
        Some("2026-10-26T07:15:34Z")
    );
}

#[test]
fn opaque_token_falls_back_to_declared_lifetime() {
    let before = chrono::Utc::now();
    let expires_at = expires_at_for_token(Some(3600), "opaque-access-token").expect("deadline");
    let parsed = chrono::DateTime::parse_from_rfc3339(&expires_at).expect("rfc3339");
    let delta = parsed.with_timezone(&chrono::Utc) - before;
    assert!(
        delta.num_seconds() >= 3599 && delta.num_seconds() <= 3601,
        "expected ~1h, got {delta}"
    );
}

#[test]
fn token_without_expiry_at_all_reports_unknown() {
    assert_eq!(expires_at_for_token(None, "opaque-access-token"), None);
}

#[test]
fn numeric_claims_with_whitespace_and_invalid_strings() {
    let token = jwt(&serde_json::json!({
        "exp": "  1792998934  ",
        "iat": "invalid-num",
        "nbf": true
    }));
    assert_eq!(claim_i64(&token, "exp"), Some(1_792_998_934));
    assert_eq!(claim_i64(&token, "iat"), None);
    assert_eq!(claim_i64(&token, "nbf"), None);
}

#[test]
fn overflowing_expires_in_returns_none_without_panicking() {
    assert_eq!(expires_at_for_token(Some(u64::MAX), "opaque-token"), None);
    assert_eq!(
        expires_at_for_token(Some(i64::MAX as u64), "opaque-token"),
        None
    );
}
