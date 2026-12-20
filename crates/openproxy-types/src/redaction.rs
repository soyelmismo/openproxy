//! Canonical secret redaction for error messages and logs.
//!
//! Single source of truth for the patterns that scrub credentials out of
//! WARN/ERROR payloads before they reach `usage.error_msg` (SQLite), the HTTP
//! error responses, the SSE error frames, the dashboard ring buffer and
//! `~/.openproxy/debug.log`.
//!
//! Security (audit H-7 + H-8): two divergent copies of this logic existed
//! (`openproxy-pricing::cost` with 4 patterns and `openproxy-db::cost` with
//! 3 — `op_live_` was missing from the DB copy, so the product's own key
//! format leaked into `usage.error_msg` in clear). Neither copy covered the
//! credential formats of the providers this gateway fronts: OAuth/JWT access
//! tokens (`eyJ…`, MiniMax/ZAI/Kiro/Codex/Claude Code), Google API keys
//! (`AIza…`), bare `Bearer <token>` mentions and Azure-style `api-key:`
//! headers. Upstream error bodies are echoed verbatim into error messages,
//! so a provider that reflects the presented token in its 401/400 body could
//! land it in logs unredacted.

use std::borrow::Cow;
use std::sync::LazyLock;

/// Hard cap on a sanitised error message (2 KiB, UTF-8 boundary safe).
pub const SANITIZED_MESSAGE_MAX_BYTES: usize = 2048;

const PAT_SK: &str = r"sk-[A-Za-z0-9_\-]{10,}";
const PAT_OP_LIVE: &str = r"op_live_[A-Za-z0-9]{16,}";
const PAT_XAPIKEY: &str = r#"(?i)"?x-api-key"?\s*:\s*"?[^\s",}]+"?"#;
const PAT_APIKEY: &str = r#"(?i)"?api[_-]key"?\s*:\s*"?[^\s",}]+"?"#;
const PAT_AUTH_BEARER: &str = r#"(?i)"?authorization"?\s*:\s*"?bearer\s+[^\s",}]+"?"#;
const PAT_AUTH_SCHEME: &str =
    r#"(?i)"?authorization"?\s*:\s*"?(basic|token|digest|mutual)\s+[^\s",}]+"?"#;
const PAT_AUTH_BARE: &str = r#"(?i)"?authorization"?\s*:\s*"?[A-Za-z0-9._~+/=-]{16,}"?"#;
const PAT_BARE_BEARER: &str = r"(?i)bearer\s+[A-Za-z0-9._~+/=-]{16,}";
const PAT_JWT: &str = r"eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}[A-Za-z0-9_.-]*";
const PAT_GOOGLE_KEY: &str = r"AIza[0-9A-Za-z_-]{30,}";
const PAT_URL_USERINFO: &str = r"(?i)(https?|socks[45][ah]?)://[^/\s@]+@";
const PAT_QUERY_SECRET: &str =
    r#"(?i)([?&](?:api[_-]?key|key|access[_-]?token|token|secret)=)[^&\s"'<>]+"#;
const PAT_COOKIE: &str = r#"(?i)"?(?:set-)?cookie"?\s*:\s*"?[^\r\n"}\]]+"?"#;
const PAT_CLOUD_TOKEN: &str = r"\b(?:gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|AKIA[0-9A-Z]{16}|xox[baprs]-[0-9A-Za-z-]{10,})\b";
const PAT_PEM_KEY: &str =
    r"(?s)-----BEGIN [A-Z0-9 ]*PRIVATE KEY-----.*?(?:-----END [A-Z0-9 ]*PRIVATE KEY-----|$)";

static RE_SK: LazyLock<regex::Regex> = LazyLock::new(|| crate::static_regex!(PAT_SK));
static RE_OP_LIVE: LazyLock<regex::Regex> = LazyLock::new(|| crate::static_regex!(PAT_OP_LIVE));
static RE_XAPIKEY: LazyLock<regex::Regex> = LazyLock::new(|| crate::static_regex!(PAT_XAPIKEY));
static RE_APIKEY: LazyLock<regex::Regex> = LazyLock::new(|| crate::static_regex!(PAT_APIKEY));
static RE_AUTH_BEARER: LazyLock<regex::Regex> =
    LazyLock::new(|| crate::static_regex!(PAT_AUTH_BEARER));
static RE_AUTH_SCHEME: LazyLock<regex::Regex> =
    LazyLock::new(|| crate::static_regex!(PAT_AUTH_SCHEME));
static RE_AUTH_BARE: LazyLock<regex::Regex> = LazyLock::new(|| crate::static_regex!(PAT_AUTH_BARE));
static RE_BARE_BEARER: LazyLock<regex::Regex> =
    LazyLock::new(|| crate::static_regex!(PAT_BARE_BEARER));
static RE_JWT: LazyLock<regex::Regex> = LazyLock::new(|| crate::static_regex!(PAT_JWT));
static RE_GOOGLE_KEY: LazyLock<regex::Regex> =
    LazyLock::new(|| crate::static_regex!(PAT_GOOGLE_KEY));
static RE_URL_USERINFO: LazyLock<regex::Regex> =
    LazyLock::new(|| crate::static_regex!(PAT_URL_USERINFO));
static RE_QUERY_SECRET: LazyLock<regex::Regex> =
    LazyLock::new(|| crate::static_regex!(PAT_QUERY_SECRET));
static RE_COOKIE: LazyLock<regex::Regex> = LazyLock::new(|| crate::static_regex!(PAT_COOKIE));
static RE_CLOUD_TOKEN: LazyLock<regex::Regex> =
    LazyLock::new(|| crate::static_regex!(PAT_CLOUD_TOKEN));
static RE_PEM_KEY: LazyLock<regex::Regex> = LazyLock::new(|| crate::static_regex!(PAT_PEM_KEY));

/// Single-pass prefilter matching the exact indices of [`PATTERNS`].
static PATTERN_SET: LazyLock<regex::RegexSet> = LazyLock::new(|| {
    match regex::RegexSet::new([
        PAT_SK,
        PAT_OP_LIVE,
        PAT_XAPIKEY,
        PAT_APIKEY,
        PAT_AUTH_BEARER,
        PAT_AUTH_SCHEME,
        PAT_AUTH_BARE,
        PAT_BARE_BEARER,
        PAT_JWT,
        PAT_GOOGLE_KEY,
        PAT_URL_USERINFO,
        PAT_QUERY_SECRET,
        PAT_COOKIE,
        PAT_CLOUD_TOKEN,
        PAT_PEM_KEY,
    ]) {
        Ok(set) => set,
        Err(e) => panic!("literal redaction regex set must compile: {e}"),
    }
});

/// The full pattern set. Order matches [`PATTERN_SET`]: each match is replaced
/// with a prefix-preserving placeholder so operators can still tell WHICH kind
/// of credential leaked, without learning its value.
static PATTERNS: &[(&LazyLock<regex::Regex>, &str)] = &[
    // OpenAI-style `sk-…` keys.
    (&RE_SK, "sk-[REDACTED]"),
    // The product's own API keys.
    (&RE_OP_LIVE, "op_live_[REDACTED]"),
    // Anthropic-style header mention.
    (&RE_XAPIKEY, "x-api-key: [REDACTED]"),
    // Azure OpenAI style header mention.
    (&RE_APIKEY, "api-key: [REDACTED]"),
    // `Authorization: Bearer …` keeps its historical replacement string
    // (dashboards and tests grep for it).
    (&RE_AUTH_BEARER, "Authorization: Bearer [REDACTED]"),
    // Other auth schemes, or a bare long credential with no scheme.
    (&RE_AUTH_SCHEME, "Authorization: [REDACTED]"),
    (&RE_AUTH_BARE, "Authorization: [REDACTED]"),
    // Bare `Bearer <credential>` without the header prefix — e.g. an OAuth
    // error body reading "token Bearer eyJ… expired". The token charset and
    // the 16-char floor keep prose like "Bearer tokens" out of the match.
    (&RE_BARE_BEARER, "Bearer [REDACTED]"),
    // JWTs / OAuth access tokens: `eyJ`-prefixed, base64url segments. The
    // signature segment may be empty (`alg: none`) or short, and JWEs carry
    // five segments — the trailing `[A-Za-z0-9_.-]*` keeps the whole token
    // inside one match.
    (&RE_JWT, "eyJ…[REDACTED]"),
    // Google API keys (`AIza` + 35 base64-ish chars).
    (&RE_GOOGLE_KEY, "AIza…[REDACTED]"),
    (&RE_URL_USERINFO, "$1://[REDACTED]@"),
    (&RE_QUERY_SECRET, "${1}[REDACTED]"),
    (&RE_COOKIE, "cookie: [REDACTED]"),
    (&RE_CLOUD_TOKEN, "[REDACTED_TOKEN]"),
    (&RE_PEM_KEY, "[REDACTED_PRIVATE_KEY]"),
];

fn redact_secrets_cow(text: &str) -> Cow<'_, str> {
    let matches = PATTERN_SET.matches(text);
    if !matches.matched_any() {
        return Cow::Borrowed(text);
    }
    let mut output = Cow::Borrowed(text);
    for idx in &matches {
        let (regex, replacement) = PATTERNS[idx];
        if let Cow::Owned(replaced) = regex.replace_all(output.as_ref(), replacement) {
            output = Cow::Owned(replaced);
        }
    }
    output
}

/// Apply every redaction pattern to `text`.
pub fn redact_secrets(text: &str) -> String {
    redact_secrets_cow(text).into_owned()
}

/// Sanitise an error message for persistence or display:
/// 1. redact every known credential format (see [`redact_secrets`]);
/// 2. truncate to [`SANITIZED_MESSAGE_MAX_BYTES`] on a UTF-8 char boundary.
pub fn sanitize_error_message(raw: &str) -> String {
    truncate_utf8_cow(redact_secrets_cow(raw), SANITIZED_MESSAGE_MAX_BYTES)
}

/// Truncate to `max_bytes` on a UTF-8 char boundary, marking the cut in-place
/// when the buffer is already owned.
fn truncate_utf8_cow(text: Cow<'_, str>, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.into_owned();
    }
    let mut idx = max_bytes;
    while idx > 0 && !text.is_char_boundary(idx) {
        idx -= 1;
    }
    match text {
        Cow::Owned(mut owned) => {
            owned.truncate(idx);
            owned.push_str("...[truncated]");
            if owned.capacity() > owned.len().saturating_mul(2) {
                owned.shrink_to_fit();
            }
            owned
        }
        Cow::Borrowed(borrowed) => {
            let mut truncated = String::with_capacity(idx + 14);
            truncated.push_str(&borrowed[..idx]);
            truncated.push_str("...[truncated]");
            truncated
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/redaction.rs"]
mod tests;
