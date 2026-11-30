// Nous Research (Nous Portal).
//
// The Portal rejects chat completions unless the OpenAI-compatible `tags` array
// carries a `user=` entry identifying the caller. Where that identity comes from
// depends on the credential kind:
//
//   * OAuth accounts send a JWT bearer whose `sub` claim IS the Portal user id,
//     so the Portal can derive it on its own -- but only when it can parse the
//     token. We extract `sub` (falling back to `email`) explicitly so the tag is
//     stable and correct for *each* account in a multi-account pool.
//   * API-key accounts (`sk-nous-...`) carry no user identity at all, and the
//     Portal answers 400 "missing tags" / "missing user tag". Those need a
//     synthetic but deterministic `user=` tag, keyed on the account label.
//
// Both branches keep `product=`/`client=` attribution and the sticky
// `session_id` routing key so prompt caches stay warm.

declare_openai_adapter!(
    /// Adapter for <https://inference-api.nousresearch.com>.
    ///
    /// Nous Research speaks OpenAI-compatible `/v1/chat/completions` with
    /// Bearer auth. Free-tier models include Hermes-4-405B and Hermes-4-70B.
    NousResearchAdapter,
    id: "nous-research",
    name: "Nous Research",
    base_url: "https://inference-api.nousresearch.com/v1",
    custom_impl: {
        fn wrap_request_body(
            &self,
            body: bytes::Bytes,
            target_format: openproxy_types::TargetFormat,
            _model: &openproxy_types::ModelId,
            resolved_target: &openproxy_types::context::ResolvedTarget,
        ) -> std::result::Result<bytes::Bytes, openproxy_types::error::CoreError> {
            if target_format != openproxy_types::TargetFormat::Openai {
                return Ok(body);
            }

            // OAuth accounts keep their JWT in `custom_meta.access_token` (the
            // pipeline leaves `api_key` empty for those). API-key accounts have
            // `custom_meta == None` and the raw key in `api_key`.
            let oauth_token = resolved_target
                .custom_meta
                .as_deref()
                .map(|m| m.access_token.as_str());
            let user_tag = nous_user_tag(
                oauth_token,
                resolved_target.api_key.as_str(),
                resolved_target.api_key_label.as_deref(),
            );
            let sticky_key = nous_sticky_key(
                oauth_token,
                resolved_target.api_key_label.as_deref(),
            );

            crate::adapters::traits::patch_json_request_body(body, |obj| {
                let mut tags = match obj.remove("tags") {
                    Some(serde_json::Value::Array(existing)) => existing,
                    _ => Vec::new(),
                };

                // Keep attribution first; the identity tag goes last.
                for tag in ["product=hermes-agent", "client=hermes-client"] {
                    if !tags.iter().any(|t| t.as_str() == Some(tag)) {
                        tags.push(serde_json::Value::String(tag.to_string()));
                    }
                }
                // Only add the identity tag when the caller did not supply a
                // `user=` of its own (Hermes sends its own attribution set).
                if !tags
                    .iter()
                    .any(|t| t.as_str().is_some_and(|s| s.starts_with("user=")))
                {
                    tags.push(serde_json::Value::String(user_tag));
                }

                obj.insert("tags".to_string(), serde_json::Value::Array(tags));

                if let Some(key) = sticky_key {
                    obj.entry("session_id")
                        .or_insert_with(|| serde_json::Value::String(key));
                }
            })
        }
    }
);

/// Builds the mandatory `user=<id>` tag.
///
/// OAuth: the Portal user id read from the JWT (`sub`, falling back to `email`),
/// so each account in the pool reports its own identity.
/// API key: a deterministic synthetic id derived from the account label, since a
/// `sk-nous-...` key carries no identity for the Portal to derive one from.
fn nous_user_tag(oauth_token: Option<&str>, api_key: &str, account_label: Option<&str>) -> String {
    if let Some(sub) = oauth_token.and_then(jwt_user) {
        return format!("user={sub}");
    }
    format!("user={}", synthetic_api_key_user(api_key, account_label))
}

/// Sticky routing key. Mirrors what the Portal sees as the stable account
/// identity, so repeated requests from one account land on the same upstream
/// instance and keep the prompt cache warm.
fn nous_sticky_key(oauth_token: Option<&str>, account_label: Option<&str>) -> Option<String> {
    oauth_token
        .and_then(jwt_user)
        .or_else(|| account_label.map(|l| l.to_string()))
}

/// The Portal's user id for an OAuth token: `sub`, falling back to `email`.
pub fn jwt_user(token: &str) -> Option<String> {
    crate::jwt::claim_str(token, "sub").or_else(|| crate::jwt::claim_str(token, "email"))
}

/// Convenience alias for the email claim, used to label OAuth accounts.
pub fn jwt_email(token: &str) -> Option<String> {
    crate::jwt::claim_str(token, "email")
}

/// Deterministic stand-in identity for API-key accounts.
///
/// Prefers the account label (stable across restarts and shared by every request
/// routed to that account), and falls back to a short digest of the key so two
/// different API keys never collapse onto the same Portal user.
fn synthetic_api_key_user(api_key: &str, account_label: Option<&str>) -> String {
    if let Some(label) = account_label.map(str::trim).filter(|l| !l.is_empty()) {
        let sanitized: String = label
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '-'
                }
            })
            .collect();
        return format!("openproxy-key-{sanitized}");
    }

    // No label: derive a short, stable id from the key itself.
    let mut hasher = <sha2::Sha256 as sha2::Digest>::new();
    sha2::Digest::update(&mut hasher, api_key.as_bytes());
    let digest = sha2::Digest::finalize(hasher);
    let short: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    format!("openproxy-key-{short}")
}

#[cfg(test)]
#[path = "../../tests/unit/adapters__nous_research.rs"]
mod tests;
