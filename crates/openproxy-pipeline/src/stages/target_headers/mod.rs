//! OpenCode canonical header propagation and synthesis.
//!
//! Propagates and translates downstream client sessions, project and
//! User-Agent into OpenCode canonical request headers. The upstream Console
//! free tier gates on:
//! 1. User-Agent: valid opencode version (>= 1.17.0, defaults to canonical
//!    OPENCODE_UA)
//! 2. `x-opencode-client: cli`
//! 3. `x-opencode-project: global`
//! 4. `x-opencode-session: ses_...` (canonical descending format)
//! 5. (absent) `x-opencode-request` must NOT be sent: the upstream free tier
//!    gate rejects it when combined with session affinity headers
//!    (`x-session-affinity`/`x-opencode-session-id`) with HTTP 403
//!    FreeTierError, and the real CLI never sends it.

use openproxy_adapters::spoofer::has_valid_opencode_version;

pub mod session;
pub use session::*;

#[inline]
fn starts_with_ignore_ascii_case(s: &str, prefix: &str) -> bool {
    s.get(..prefix.len())
        .is_some_and(|sub| sub.eq_ignore_ascii_case(prefix))
}

/// `true` when a header NAME looks like a credential. Applied on top of
/// every prefix allowlist: the prefixes enumerate the extension headers a
/// provider accepts, and they keep growing, so a name that carries a
/// credential (key/token/secret/auth/password/credential) is never forwarded
/// from the client to the upstream, whatever the prefix allows.
fn is_credential_header_name(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    // Exact names that merely LOOK credential-shaped: `tokentype` carries a
    // type marker (e.g. `API_KEY`), never a secret value, and the kiro
    // adapter deliberately forwards it.
    if name == "tokentype" {
        return false;
    }
    name.contains("key")
        || name.contains("token")
        || name.contains("secret")
        || name.contains("auth")
        || name.contains("password")
        || name.contains("credential")
        || name.contains("cookie")
        || name.contains("tenant")
        || name == "host"
        || name.starts_with("x-forwarded-")
        || name == "x-real-ip"
}

fn propagate_matching_headers<P>(
    headers: &mut Vec<(String, String)>,
    request_headers: &std::collections::BTreeMap<String, String>,
    predicate: P,
) where
    P: Fn(&str) -> bool,
{
    for (k, v) in request_headers {
        // ROOT FIX (security audit): the antigravity `x-goog-*` allowlist
        // forwarded any x-goog-* header except two names, so a client could
        // inject `x-goog-api-key` and override or plant upstream
        // credentials. Every prefix allowlist now stops at credential-shaped
        // names.
        if predicate(k) && !is_credential_header_name(k) {
            upsert_header(headers, k, v.clone());
        }
    }
}

fn extract_explicit_session_id<'a>(
    request_headers: &'a std::collections::BTreeMap<String, String>,
    extra_keys: &[&str],
) -> Option<&'a str> {
    const BASE_KEYS: &[&str] = &["x-conversation-id", "x-session-id", "session-id"];
    BASE_KEYS
        .iter()
        .chain(extra_keys.iter())
        .find_map(|key| get_header_val(request_headers, key))
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

pub fn propagate_opencode_headers(
    headers: &mut Vec<(String, String)>,
    request_headers: &std::collections::BTreeMap<String, String>,
    openai_req: &openproxy_types::OpenAIRequest,
) {
    // 1. Session affinity: downstream session, or canonical derivation.
    let canonical = resolve_canonical_session(request_headers, openai_req);
    OpenCodeSessionTranslator.apply_session(headers, &canonical);

    // 2. Request ID: the upstream free tier gate rejects requests carrying
    //    `x-opencode-request` (verified: affinity+request -> 403 FreeTierError,
    //    each alone -> 200). The real CLI never sends it, so drop any value
    //    inherited from a downstream client instead of synthesizing one.
    headers.retain(|(k, _)| !k.eq_ignore_ascii_case("x-opencode-request"));

    if let Some(parent_session) =
        get_header_val(request_headers, "x-parent-session-id").filter(|s| !s.trim().is_empty())
    {
        upsert_header(
            headers,
            "x-parent-session-id",
            parent_session.trim().to_string(),
        );
    }

    if let Some(beta) =
        get_header_val(request_headers, "anthropic-beta").filter(|s| !s.trim().is_empty())
    {
        upsert_header(headers, "anthropic-beta", beta.trim().to_string());
    }

    let client = get_header_val(request_headers, "x-opencode-client")
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("cli");
    upsert_header(headers, "x-opencode-client", client.to_string());

    let project = get_header_val(request_headers, "x-opencode-project")
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("global");
    upsert_header(headers, "x-opencode-project", project.to_string());

    let cur_ua = openproxy_adapters::spoofer::current_opencode_ua();
    let ua = get_header_val(request_headers, "user-agent")
        .filter(|u| has_valid_opencode_version(u))
        .unwrap_or(&cur_ua);
    upsert_header(headers, "User-Agent", ua.to_string());

    propagate_matching_headers(headers, request_headers, |k| {
        starts_with_ignore_ascii_case(k, "x-opencode-")
            && !k.eq_ignore_ascii_case("x-opencode-session")
            && !k.eq_ignore_ascii_case("x-opencode-request")
            && !k.eq_ignore_ascii_case("x-opencode-client")
            && !k.eq_ignore_ascii_case("x-opencode-project")
    });
}

/// Forwards trace IDs, custom client extension headers and safe `x-goog-*`
/// headers for Google Antigravity, while preserving machine identity and
/// auth and dropping bot-triggering headers.
pub fn propagate_antigravity_headers(
    headers: &mut Vec<(String, String)>,
    request_headers: &std::collections::BTreeMap<String, String>,
) {
    propagate_matching_headers(headers, request_headers, |k| {
        starts_with_ignore_ascii_case(k, "x-cloudaicompanion-")
            || starts_with_ignore_ascii_case(k, "x-antigravity-")
            || (starts_with_ignore_ascii_case(k, "x-client-")
                && !k.eq_ignore_ascii_case("x-client-name")
                && !k.eq_ignore_ascii_case("x-client-version"))
            || (starts_with_ignore_ascii_case(k, "x-goog-")
                && !k.eq_ignore_ascii_case("x-goog-api-client")
                && !k.eq_ignore_ascii_case("x-goog-user-project"))
    });
}

/// Forwards `anthropic-beta` (prompt caching and extended output),
/// `x-mavis-*`, `minimax-*` and custom client headers for MiniMax Coding /
/// Mavis, preserving auth credentials. A downstream session or conversation
/// id is formatted into `x-mavis-session-id`.
pub fn propagate_minimax_headers(
    headers: &mut Vec<(String, String)>,
    request_headers: &std::collections::BTreeMap<String, String>,
) {
    propagate_matching_headers(headers, request_headers, |k| {
        k.eq_ignore_ascii_case("anthropic-beta")
            || starts_with_ignore_ascii_case(k, "x-mavis-")
            || starts_with_ignore_ascii_case(k, "x-minimax-")
            || starts_with_ignore_ascii_case(k, "minimax-")
    });

    if let Some(session_id) = extract_explicit_session_id(request_headers, &[]) {
        MiniMaxSessionTranslator.apply_session(headers, session_id);
    }
}

/// Forwards `x-cline-*`, `cline-*` and canonical IDE context headers
/// (`x-platform`, `x-platform-version`, `x-client-version`, `x-client-type`,
/// `x-core-version`, `x-is-multiroot`) so live Cline extensions override the
/// defaults, preserving auth credentials.
pub fn propagate_cline_headers(
    headers: &mut Vec<(String, String)>,
    request_headers: &std::collections::BTreeMap<String, String>,
) {
    propagate_matching_headers(headers, request_headers, |k| {
        starts_with_ignore_ascii_case(k, "x-cline-")
            || starts_with_ignore_ascii_case(k, "cline-")
            || k.eq_ignore_ascii_case("x-platform")
            || k.eq_ignore_ascii_case("x-platform-version")
            || k.eq_ignore_ascii_case("x-client-version")
            || k.eq_ignore_ascii_case("x-client-type")
            || k.eq_ignore_ascii_case("x-core-version")
            || k.eq_ignore_ascii_case("x-is-multiroot")
    });
}

/// Forwards `x-kilocode-*`, `kilocode-*` and client identity headers
/// (`x-client-version`, `x-client-type`, `x-title`, `http-referer`) so live
/// Kilocode tools override the defaults.
pub fn propagate_kilocode_headers(
    headers: &mut Vec<(String, String)>,
    request_headers: &std::collections::BTreeMap<String, String>,
) {
    propagate_matching_headers(headers, request_headers, |k| {
        starts_with_ignore_ascii_case(k, "x-kilocode-")
            || starts_with_ignore_ascii_case(k, "kilocode-")
            || k.eq_ignore_ascii_case("x-client-version")
            || k.eq_ignore_ascii_case("x-client-type")
            || k.eq_ignore_ascii_case("x-title")
            || k.eq_ignore_ascii_case("http-referer")
    });
}

/// Forwards `x-codex-*`, `codex-*`, `chatgpt-account-id` and CLI identity
/// headers (`originator`, `version`, `origin`), preserving auth credentials.
/// Session affinity (`session-id`, `x-session-id`, `x-conversation-id`,
/// `x-codex-session`) is extracted or synthesized so the upstream load
/// balancer pins a conversation to one GPU worker for prompt caching.
pub fn propagate_codex_headers(
    headers: &mut Vec<(String, String)>,
    request_headers: &std::collections::BTreeMap<String, String>,
    openai_req: &openproxy_types::OpenAIRequest,
) {
    propagate_matching_headers(headers, request_headers, |k| {
        starts_with_ignore_ascii_case(k, "x-codex-")
            || starts_with_ignore_ascii_case(k, "codex-")
            || k.eq_ignore_ascii_case("chatgpt-account-id")
            || k.eq_ignore_ascii_case("originator")
            || k.eq_ignore_ascii_case("version")
            || k.eq_ignore_ascii_case("origin")
            || k.eq_ignore_ascii_case("session-id")
            || k.eq_ignore_ascii_case("session_id")
            || k.eq_ignore_ascii_case("thread-id")
            || k.eq_ignore_ascii_case("thread_id")
            || k.eq_ignore_ascii_case("x-client-request-id")
            || k.eq_ignore_ascii_case("x-conversation-id")
            || k.eq_ignore_ascii_case("conversation-id")
            || k.eq_ignore_ascii_case("conversation_id")
            || k.eq_ignore_ascii_case("x-session-id")
            || k.eq_ignore_ascii_case("x-openai-internal-codex-residency")
    });

    let canonical = resolve_canonical_session(request_headers, openai_req);
    CodexSessionTranslator.apply_session(headers, &canonical);
}

/// Forwards `x-kiro-*`, `kiro-*`, `anthropic-beta`,
/// `x-amzn-bedrock-cache-control`, `amz-sdk-invocation-id`, `amz-sdk-request`,
/// `tokentype` and `x-amz-user-agent` for Kiro AI (AWS CodeWhisperer).
/// Session affinity comes from `x-conversation-id`, `x-session-id` or
/// `session-id`.
pub fn propagate_kiro_headers(
    headers: &mut Vec<(String, String)>,
    request_headers: &std::collections::BTreeMap<String, String>,
) {
    propagate_matching_headers(headers, request_headers, |k| {
        starts_with_ignore_ascii_case(k, "x-kiro-")
            || starts_with_ignore_ascii_case(k, "kiro-")
            || k.eq_ignore_ascii_case("anthropic-beta")
            || k.eq_ignore_ascii_case("x-amzn-bedrock-cache-control")
            || k.eq_ignore_ascii_case("amz-sdk-invocation-id")
            || k.eq_ignore_ascii_case("amz-sdk-request")
            || k.eq_ignore_ascii_case("tokentype")
            || k.eq_ignore_ascii_case("x-amz-user-agent")
    });

    if let Some(session_id) = extract_explicit_session_id(request_headers, &[]) {
        KiroSessionTranslator.apply_session(headers, session_id);
    }
}

/// Forwards `x-command-code-*`, `command-code-*`, `cmd-*`,
/// `x-cli-environment`, `x-project-slug`, `x-taste-learning` and
/// `x-command-code-version`. Session continuity comes from
/// `x-conversation-id`, `x-session-id` or `session-id`.
pub fn propagate_commandcode_headers(
    headers: &mut Vec<(String, String)>,
    request_headers: &std::collections::BTreeMap<String, String>,
) {
    propagate_matching_headers(headers, request_headers, |k| {
        starts_with_ignore_ascii_case(k, "x-command-code-")
            || starts_with_ignore_ascii_case(k, "command-code-")
            || starts_with_ignore_ascii_case(k, "cmd-")
            || k.eq_ignore_ascii_case("x-command-code-version")
            || k.eq_ignore_ascii_case("x-cli-environment")
            || k.eq_ignore_ascii_case("x-project-slug")
            || k.eq_ignore_ascii_case("x-taste-learning")
            || k.eq_ignore_ascii_case("x-session-id")
            || k.eq_ignore_ascii_case("x-session-affinity")
    });

    let session_id = extract_explicit_session_id(
        request_headers,
        &["x-command-code-session-id", "x-commandcode-session-id"],
    )
    .map_or_else(
        || derive_conversation_affinity(&openproxy_types::OpenAIRequest::default()),
        str::to_string,
    );

    CommandCodeSessionTranslator.apply_session(headers, &session_id);
}

/// Dispatches header propagation to the provider adapter or explicit client profile,
/// so callers do not duplicate the provider-specific translation and session affinity mapping.
pub fn propagate_provider_target_headers(
    headers: &mut Vec<(String, String)>,
    provider_id: &str,
    adapter_id: &str,
    req_headers: &std::collections::BTreeMap<String, String>,
    openai_req: &openproxy_types::OpenAIRequest,
    codex_workspace_id: Option<&str>,
) {
    propagate_provider_target_headers_with_profile(
        headers,
        provider_id,
        adapter_id,
        req_headers,
        openai_req,
        codex_workspace_id,
        None,
    );
}

/// Extended dispatch supporting an optional explicit [`openproxy_types::ClientProfile`].
pub fn propagate_provider_target_headers_with_profile(
    headers: &mut Vec<(String, String)>,
    provider_id: &str,
    adapter_id: &str,
    req_headers: &std::collections::BTreeMap<String, String>,
    openai_req: &openproxy_types::OpenAIRequest,
    codex_workspace_id: Option<&str>,
    client_profile: Option<openproxy_types::ClientProfile>,
) {
    let profile_str = client_profile.map_or("", |p| p.as_str());
    let matches = |prefix: &str| {
        profile_str.starts_with(prefix)
            || provider_id.starts_with(prefix)
            || adapter_id.starts_with(prefix)
    };

    // If an explicit client profile is requested, inject the baseline spoofer headers
    // for that client profile first (e.g. User-Agent, betas, etc.).
    if let Some(profile) = client_profile {
        let baseline = openproxy_adapters::spoofer::headers_for_client_profile(
            profile,
            Some(&openai_req.model),
        );
        for (k, v) in baseline {
            upsert_header(headers, &k, v);
        }
    }

    if matches("opencode") {
        propagate_opencode_headers(headers, req_headers, openai_req);
    } else if matches("antigravity")
        || provider_id == "agy"
        || adapter_id == "agy"
        || profile_str == "antigravity"
    {
        propagate_antigravity_headers(headers, req_headers);
    } else if matches("minimax") {
        propagate_minimax_headers(headers, req_headers);
    } else if matches("cline") {
        propagate_cline_headers(headers, req_headers);
    } else if matches("kilocode") {
        propagate_kilocode_headers(headers, req_headers);
    } else if matches("codex") {
        propagate_codex_headers(headers, req_headers, openai_req);
        if let Some(ws) = codex_workspace_id
            && !headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("chatgpt-account-id"))
        {
            headers.push(("chatgpt-account-id".to_string(), ws.to_string()));
        }
    } else if matches("kiro") {
        propagate_kiro_headers(headers, req_headers);
    } else if matches("commandcode")
        || provider_id == "cmd"
        || adapter_id == "cmd"
        || profile_str == "commandcode"
    {
        propagate_commandcode_headers(headers, req_headers);
    } else if matches("codebuddy") {
        propagate_codebuddy_headers(headers, req_headers, openai_req);
    } else if provider_id == "claude-code" || profile_str == "claude-code" {
        propagate_claude_headers(headers, req_headers);
    }

    let effective_provider = if let Some(profile) = client_profile {
        profile.as_str()
    } else {
        provider_id
    };
    apply_provider_session_affinity(
        headers,
        effective_provider,
        adapter_id,
        req_headers,
        openai_req,
    );
}

/// Forwards `x-codebuddy-*`, `codebuddy-*` and client identity headers
/// (`x-ide-type`, `x-ide-name`, `x-ide-version`, `x-product`,
/// `x-agent-intent`, `x-codebuddy-request`), preserving the downstream
/// CodeBuddy User-Agent. Session continuity (`X-Conversation-ID`) is extracted
/// or derived so Tencent Cloud load balances a multi-turn conversation onto
/// one GPU worker for prefix KV cache hits.
pub fn propagate_codebuddy_headers(
    headers: &mut Vec<(String, String)>,
    request_headers: &std::collections::BTreeMap<String, String>,
    openai_req: &openproxy_types::OpenAIRequest,
) {
    propagate_matching_headers(headers, request_headers, |k| {
        starts_with_ignore_ascii_case(k, "x-codebuddy-")
            || starts_with_ignore_ascii_case(k, "codebuddy-")
            || starts_with_ignore_ascii_case(k, "x-ide-")
            || k.eq_ignore_ascii_case("x-product")
            || k.eq_ignore_ascii_case("x-agent-intent")
            || k.eq_ignore_ascii_case("x-codebuddy-request")
    });

    if let Some(ua) = get_header_val(request_headers, "user-agent")
        && ua.to_ascii_lowercase().contains("codebuddy")
    {
        upsert_header(headers, "User-Agent", ua.to_string());
    }

    let canonical = resolve_canonical_session(request_headers, openai_req);
    CodeBuddySessionTranslator.apply_session(headers, &canonical);
}

/// Forwards `anthropic-beta`, `x-claude-code-session-id`, `x-client-request-id`,
/// `anthropic-dangerous-direct-browser-access`, and `x-app`.
/// Merges downstream `anthropic-beta` values with existing upstream betas without duplicates.
pub fn propagate_claude_headers(
    headers: &mut Vec<(String, String)>,
    request_headers: &std::collections::BTreeMap<String, String>,
) {
    // Forward an SDK identity as a coherent profile only for a native CLI
    // request, never mix arbitrary downstream x-stainless fields into it.
    let native_cli = get_header_val(request_headers, "user-agent")
        .is_some_and(|ua| ua.starts_with("claude-cli/"))
        && get_header_val(request_headers, "x-app") == Some("cli");
    for (k, v) in request_headers {
        let lk = k.to_ascii_lowercase();
        if lk == "x-claude-code-session-id"
            || lk == "x-client-request-id"
            || (native_cli
                && (lk == "x-app"
                    || lk == "anthropic-dangerous-direct-browser-access"
                    || lk.starts_with("x-stainless-")
                    || lk == "anthropic-version"))
        {
            upsert_header(headers, k, v.clone());
        } else if lk == "user-agent" && native_cli {
            upsert_header(headers, "User-Agent", v.clone());
        } else if lk == "anthropic-beta" {
            if let Some(pos) = headers
                .iter()
                .position(|(hk, _)| hk.eq_ignore_ascii_case("anthropic-beta"))
            {
                let existing = &headers[pos].1;
                let mut set: Vec<String> = existing
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                for requested in v.split(',').map(|s| s.trim()).filter(|s| !s.is_empty()) {
                    if !set.iter().any(|item| item.eq_ignore_ascii_case(requested)) {
                        set.push(requested.to_string());
                    }
                }
                headers[pos].1 = set.join(",");
            } else {
                headers.push((k.clone(), v.clone()));
            }
        }
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/stages__target_headers__propagation_tests.rs"]
mod propagation_tests;
#[cfg(test)]
#[path = "../../../tests/unit/stages__target_headers__tests.rs"]
mod tests;
