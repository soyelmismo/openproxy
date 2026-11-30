//! Unverified JWT claim reading for portal-issued OAuth access tokens.
//!
//! RFC 6749 §5.1 makes `expires_in` optional, and several portals (Nous Portal
//! among them) answer `/api/oauth/token` with only `access_token` and
//! `token_type`: the real lifetime lives in the token's own `exp` claim.
//!
//! That distinction is not cosmetic. An account row whose `expires_at` is NULL
//! is treated as "fresh forever" by both the OAuth refresh scheduler and the
//! pipeline's pre-dispatch refresh decision, so it never renews: the access
//! token lapses and the next request is a 401 that marks the account unhealthy.
//! Deriving the deadline from `exp` is what keeps the renewal paths able to see
//! the token at all.
//!
//! Signature verification is the transport's job (TLS to the portal, plus the
//! upstream's own auth check). These helpers only read claims for attribution
//! and expiry, never to authenticate.

use base64::Engine as _;

/// Decodes the payload segment of a JWT into JSON.
///
/// Accepts both unpadded and padded base64url, since portals differ. Returns
/// `None` for anything that is not a three-segment JWT with a JSON payload, so
/// opaque tokens fall through to their declared `expires_in` instead of erroring.
pub fn payload_json(token: &str) -> Option<serde_json::Value> {
    let payload = token.split('.').nth(1)?;
    if payload.is_empty() {
        return None;
    }
    let decoded = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        .or_else(|_| base64::engine::general_purpose::URL_SAFE.decode(payload))
        .ok()?;
    serde_json::from_slice(&decoded).ok()
}

/// A string claim from an unverified JWT payload.
///
/// Empty strings read as absent: portals sometimes emit `""` for an unset claim,
/// and callers use `Option` to mean "not present".
pub fn claim_str(token: &str, claim: &str) -> Option<String> {
    let value = payload_json(token)?.get(claim)?.as_str()?.to_string();
    if value.is_empty() { None } else { Some(value) }
}

/// A numeric claim from an unverified JWT payload.
///
/// `exp` and `iat` are NumericDate per RFC 7519 §2, but some issuers emit them
/// as strings; both spellings are accepted.
pub fn claim_i64(token: &str, claim: &str) -> Option<i64> {
    let value = payload_json(token)?.get(claim)?.clone();
    value
        .as_i64()
        .or_else(|| value.as_u64().and_then(|v| i64::try_from(v).ok()))
        .or_else(|| value.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
}

/// The `exp` claim as a UTC timestamp.
pub fn exp_timestamp(token: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    chrono::DateTime::from_timestamp(claim_i64(token, "exp")?, 0)
}

/// The `exp` claim formatted the way `accounts.expires_at` is stored.
pub fn exp_rfc3339(token: &str) -> Option<String> {
    Some(
        exp_timestamp(token)?
            .format("%Y-%m-%dT%H:%M:%SZ")
            .to_string(),
    )
}

/// Deadline for a freshly issued access token.
///
/// The `exp` claim wins over `expires_in` when both exist: `expires_in` is a
/// duration counted from when the response was read, so it drifts by however
/// long the exchange took and by the caller's scheduling, while `exp` is an
/// absolute instant the issuer computed. `expires_in` remains the fallback for
/// opaque tokens, which is the only deadline those can offer.
///
/// Returns `None` only when the token carries neither, which callers must treat
/// as "unknown deadline" rather than "no deadline".
pub fn expires_at_for_token(expires_in: Option<u64>, access_token: &str) -> Option<String> {
    exp_rfc3339(access_token).or_else(|| {
        expires_in
            .and_then(|secs| i64::try_from(secs).ok())
            .and_then(chrono::TimeDelta::try_seconds)
            .and_then(|delta| chrono::Utc::now().checked_add_signed(delta))
            .map(|dt| dt.format("%Y-%m-%dT%H:%M:%SZ").to_string())
    })
}

#[cfg(test)]
#[path = "../tests/unit/jwt.rs"]
mod tests;
