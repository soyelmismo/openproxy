//! Provider Session Affinity and Session ID Translation.
//!
//! Provides the [`ProviderSessionTranslator`] trait and centralized affinity
//! resolution, so multi-turn agent conversations route to the same upstream
//! GPU worker node for prefix prompt KV cache hits across OpenAI Codex,
//! OpenCode, CodeBuddy / Tencent Cloud, CommandCode, MiniMax / Mavis,
//! Kiro / AWS Bedrock, Google Antigravity and generic providers.

use openproxy_adapters::spoofer::translate_session_id;
use openproxy_types::OpenAIRequest;
use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash, Hasher};

/// Provider adapters implement this to translate canonical session affinity
/// into upstream-specific headers, key conventions and protocol requirements.
pub trait ProviderSessionTranslator: Send + Sync {
    fn apply_session(&self, headers: &mut Vec<(String, String)>, canonical_session: &str);
}

/// Replaces the value of an existing key regardless of its casing, otherwise
/// appends a new `(key, value)` pair.
pub use openproxy_adapters::spoofer::upsert_header;

/// Case-insensitive lookup in a `BTreeMap`.
#[inline]
pub fn get_header_val<'a>(headers: &'a BTreeMap<String, String>, key: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.as_str())
}

/// Hashes the invariant root messages (system prompt, first user turn).
/// Those stay identical across turns 1..N, so a request without explicit
/// client session headers still gets stable upstream session affinity and
/// prefix prompt KV cache reuse.
pub fn derive_conversation_affinity(openai_req: &OpenAIRequest) -> String {
    let mut hasher = DefaultHasher::new();

    if let Some(sys) = openai_req.messages.iter().find(|m| m.role == "system") {
        sys.role.hash(&mut hasher);
        openproxy_types::extract_content_text(&sys.content).hash(&mut hasher);
    }

    // First user turn, falling back to the first message of any role.
    if let Some(user) = openai_req.messages.iter().find(|m| m.role == "user") {
        user.role.hash(&mut hasher);
        openproxy_types::extract_content_text(&user.content).hash(&mut hasher);
    } else if let Some(first) = openai_req.messages.first() {
        first.role.hash(&mut hasher);
        openproxy_types::extract_content_text(&first.content).hash(&mut hasher);
    }

    format!("sess-openproxy-{:016x}", hasher.finish())
}

/// Explicit session id from headers or body, else the derived affinity.
pub fn resolve_canonical_session(
    request_headers: &BTreeMap<String, String>,
    openai_req: &OpenAIRequest,
) -> String {
    const CANDIDATE_HEADERS: &[&str] = &[
        "x-session-id",
        "session-id",
        "session_id",
        "x-conversation-id",
        "conversation-id",
        "conversation_id",
        "x-session-affinity",
        "x-opencode-session",
        "x-codex-session",
        "x-codebuddy-session-id",
        "x-claude-code-session-id",
        "x-command-code-session-id",
        "x-commandcode-session-id",
        "x-mavis-session-id",
        "thread-id",
        "thread_id",
    ];

    for &header_name in CANDIDATE_HEADERS {
        if let Some(val) = get_header_val(request_headers, header_name) {
            let clean = val.trim().trim_matches('"');
            if !clean.is_empty() {
                return clean.to_string();
            }
        }
    }

    if let Some(ref user) = openai_req.user {
        let clean = user.trim().trim_matches('"');
        if !clean.is_empty() {
            return clean.to_string();
        }
    }

    if let Some(extra_session) = openai_req
        .extra
        .get("session_id")
        .or_else(|| openai_req.extra.get("conversation_id"))
        .and_then(|v| v.as_str())
    {
        let clean = extra_session.trim().trim_matches('"');
        if !clean.is_empty() {
            return clean.to_string();
        }
    }

    // Fallback: derive the deterministic conversation affinity.
    derive_conversation_affinity(openai_req)
}

/// OpenAI Codex (`chatgpt.com`). Propagates every session affinity header
/// used by OpenAI and Cloudflare ingress.
#[derive(Debug, Clone, Copy, Default)]
pub struct CodexSessionTranslator;

impl ProviderSessionTranslator for CodexSessionTranslator {
    fn apply_session(&self, headers: &mut Vec<(String, String)>, canonical_session: &str) {
        const CODEX_SESSION_HEADERS: &[&str] = &[
            "session-id",
            "x-session-id",
            "x-conversation-id",
            "x-codex-session",
            "x-session-affinity",
        ];
        for key in CODEX_SESSION_HEADERS {
            if !headers.iter().any(|(k, _)| k.eq_ignore_ascii_case(key)) {
                headers.push((key.to_string(), canonical_session.to_string()));
            }
        }
    }
}

/// OpenCode. Converts arbitrary session tokens into valid OpenCode
/// `ses_{hex24}` identifiers.
#[derive(Debug, Clone, Copy, Default)]
pub struct OpenCodeSessionTranslator;

impl ProviderSessionTranslator for OpenCodeSessionTranslator {
    fn apply_session(&self, headers: &mut Vec<(String, String)>, canonical_session: &str) {
        let translated = translate_session_id(canonical_session, None);
        upsert_header(headers, "x-opencode-session", translated);
    }
}

/// CodeBuddy (Tencent Cloud). Requires UUID formatting for
/// `x-conversation-id`: explicit downstream session headers pass through,
/// derived sessions become deterministic UUIDs.
#[derive(Debug, Clone, Copy, Default)]
pub struct CodeBuddySessionTranslator;

impl ProviderSessionTranslator for CodeBuddySessionTranslator {
    fn apply_session(&self, headers: &mut Vec<(String, String)>, canonical_session: &str) {
        let session_val =
            if !canonical_session.is_empty() && !canonical_session.starts_with("sess-openproxy-") {
                canonical_session.to_string()
            } else {
                openproxy_types::format_as_v4_uuid(canonical_session)
            };
        upsert_header(headers, "x-conversation-id", session_val);
    }
}

/// Command Code Go. Binds session affinity to `x-session-id`,
/// `x-conversation-id` and `x-session-affinity`.
#[derive(Debug, Clone, Copy, Default)]
pub struct CommandCodeSessionTranslator;

impl ProviderSessionTranslator for CommandCodeSessionTranslator {
    fn apply_session(&self, headers: &mut Vec<(String, String)>, canonical_session: &str) {
        upsert_header(headers, "x-session-id", canonical_session.to_string());
        upsert_header(headers, "x-conversation-id", canonical_session.to_string());
        upsert_header(headers, "x-session-affinity", canonical_session.to_string());
    }
}

/// MiniMax Coding (Mavis). Normalizes session affinity to
/// `x-mavis-session-id` with the required `session_` prefix.
#[derive(Debug, Clone, Copy, Default)]
pub struct MiniMaxSessionTranslator;

impl ProviderSessionTranslator for MiniMaxSessionTranslator {
    fn apply_session(&self, headers: &mut Vec<(String, String)>, canonical_session: &str) {
        let clean = canonical_session.trim();
        let session_val = if clean.starts_with("session_") {
            clean.to_string()
        } else {
            format!("session_{clean}")
        };
        upsert_header(headers, "x-mavis-session-id", session_val);
    }
}

/// Kiro AI (AWS CodeWhisperer Bedrock). Maps session continuity to
/// `x-conversation-id`.
#[derive(Debug, Clone, Copy, Default)]
pub struct KiroSessionTranslator;

impl ProviderSessionTranslator for KiroSessionTranslator {
    fn apply_session(&self, headers: &mut Vec<(String, String)>, canonical_session: &str) {
        upsert_header(headers, "x-conversation-id", canonical_session.to_string());
    }
}

/// Google Antigravity (Cloud Code). Maps session continuity to
/// `x-vscode-sessionid` and `x-session-affinity`.
#[derive(Debug, Clone, Copy, Default)]
pub struct AntigravitySessionTranslator;

impl ProviderSessionTranslator for AntigravitySessionTranslator {
    fn apply_session(&self, headers: &mut Vec<(String, String)>, canonical_session: &str) {
        let uuid_val = openproxy_types::format_as_v4_uuid(canonical_session);
        upsert_header(headers, "x-vscode-sessionid", uuid_val);
        upsert_header(headers, "x-session-affinity", canonical_session.to_string());
    }
}

/// Claude Code / Anthropic. Maps session continuity to `x-claude-code-session-id`.
#[derive(Debug, Clone, Copy, Default)]
pub struct ClaudeCodeSessionTranslator;

impl ProviderSessionTranslator for ClaudeCodeSessionTranslator {
    fn apply_session(&self, headers: &mut Vec<(String, String)>, canonical_session: &str) {
        let uuid_val = openproxy_types::format_as_v4_uuid(canonical_session);
        upsert_header(headers, "x-claude-code-session-id", uuid_val);
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct DefaultSessionTranslator;

impl ProviderSessionTranslator for DefaultSessionTranslator {
    fn apply_session(&self, headers: &mut Vec<(String, String)>, canonical_session: &str) {
        if !headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("x-session-affinity"))
        {
            headers.push((
                "x-session-affinity".to_string(),
                canonical_session.to_string(),
            ));
        }
        if !headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("x-conversation-id"))
        {
            headers.push((
                "x-conversation-id".to_string(),
                canonical_session.to_string(),
            ));
        }
        if !headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("session-id"))
        {
            headers.push(("session-id".to_string(), canonical_session.to_string()));
        }
    }
}

/// The static [`ProviderSessionTranslator`] for this provider or adapter.
pub fn resolve_session_translator(
    provider_id: &str,
    adapter_id: &str,
) -> &'static dyn ProviderSessionTranslator {
    let matches = |prefix: &str| provider_id.starts_with(prefix) || adapter_id.starts_with(prefix);

    if matches("codex") {
        &CodexSessionTranslator
    } else if matches("opencode") {
        &OpenCodeSessionTranslator
    } else if matches("codebuddy") {
        &CodeBuddySessionTranslator
    } else if matches("commandcode") || provider_id == "cmd" || adapter_id == "cmd" {
        &CommandCodeSessionTranslator
    } else if matches("minimax") {
        &MiniMaxSessionTranslator
    } else if matches("kiro") {
        &KiroSessionTranslator
    } else if matches("antigravity") || provider_id == "agy" || adapter_id == "agy" {
        &AntigravitySessionTranslator
    } else if provider_id == "claude-code" {
        &ClaudeCodeSessionTranslator
    } else {
        &DefaultSessionTranslator
    }
}

/// Resolves the canonical session affinity and applies provider-specific headers.
pub fn apply_provider_session_affinity(
    headers: &mut Vec<(String, String)>,
    provider_id: &str,
    adapter_id: &str,
    request_headers: &BTreeMap<String, String>,
    openai_req: &OpenAIRequest,
) {
    let canonical = resolve_canonical_session(request_headers, openai_req);
    let translator = resolve_session_translator(provider_id, adapter_id);
    translator.apply_session(headers, &canonical);
}

#[cfg(test)]
#[path = "../../../tests/unit/stages__target_headers__session.rs"]
mod tests;
