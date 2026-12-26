use super::{ClientSpoofer, DynamicHeaderOverrides, merge_header_refs, parse_env_extra_headers};
use crate::upstream::UpstreamClient;
use http::HeaderValue;
use rand::RngExt;
use std::sync::Arc;

pub const OPENCODE_UA: &str = "opencode/latest/2.3.2/cli";

/// Default OpenCode CLI version used for UA generation and validation.
pub const DEFAULT_OPENCODE_VERSION: &str = "2.3.2";

/// npm registry URL for the latest opencode CLI version.
///
/// OpenCode publishes two npm lines: `opencode-ai` (1.x, frozen at 1.19.6) and
/// `@opencode/cli` (2.x, actively released). Polling the 1.x package while the
/// UA announces 2.x does not fail loudly: the dynamic override silently
/// replaces the compiled default and the UA degrades to the old line on the
/// first model discovery. Configurable via
/// `OPENPROXY_OPENCODE_LATEST_VERSION_URL`.
pub const OPENCODE_LATEST_VERSION_URL: &str = "https://registry.npmjs.org/@opencode/cli/latest";

static OPENCODE_OVERRIDES: DynamicHeaderOverrides = DynamicHeaderOverrides::new();

use super::safe_env_value;

/// Canonical npm registry URL for OpenCode CLI, configurable via
/// `OPENPROXY_OPENCODE_LATEST_VERSION_URL`.
pub fn opencode_latest_version_url() -> String {
    safe_env_value("OPENPROXY_OPENCODE_LATEST_VERSION_URL")
        .unwrap_or_else(|| OPENCODE_LATEST_VERSION_URL.to_string())
}

/// Set dynamic version override for OpenCode in memory at runtime without recompiling.
pub fn set_dynamic_opencode_version(ver: impl Into<String>) {
    OPENCODE_OVERRIDES.set_version(ver);
}

/// Resolve current OpenCode version string.
pub fn current_opencode_version() -> String {
    let ver = OPENCODE_OVERRIDES.current_version("OPENPROXY_OPENCODE_VERSION", "");
    if !ver.is_empty() {
        return ver;
    }
    safe_env_value("OPENCODE_CLIENT_VERSION")
        .unwrap_or_else(|| DEFAULT_OPENCODE_VERSION.to_string())
}

/// Dynamic OpenCode User-Agent (4-segment format matching the real CLI).
pub fn current_opencode_ua() -> String {
    if let Some(override_ua) = OPENCODE_OVERRIDES.current_extra_header("user-agent") {
        return override_ua;
    }
    if let Some(env_ua) = safe_env_value("OPENPROXY_OPENCODE_USER_AGENT")
        .or_else(|| safe_env_value("OPENCODE_USER_AGENT"))
    {
        return env_ua;
    }
    format!("opencode/latest/{}/cli", current_opencode_version())
}

/// Asynchronously queries the npm registry for the latest OpenCode CLI version
/// and updates the in-memory dynamic version state if changed.
pub async fn refresh_opencode_version(upstream_client: &Arc<UpstreamClient>) -> Option<String> {
    use crate::upstream::{CancellationToken, TimeoutProfile, UpstreamRequest};

    let url = opencode_latest_version_url();
    let mut req = UpstreamRequest::get(&url);
    if let Ok(accept) = HeaderValue::from_str("application/json") {
        req.headers.insert(http::header::ACCEPT, accept);
    }
    if let Ok(ua) = HeaderValue::from_str(&current_opencode_ua()) {
        req.headers.insert(http::header::USER_AGENT, ua);
    }

    let cancel = CancellationToken::new();
    let resp = upstream_client
        .call(req, TimeoutProfile::OAuth, cancel)
        .await
        .ok()?;

    if !resp.status.is_success() {
        return None;
    }

    let body = resp.collect().await.ok()?;
    let json: serde_json::Value = serde_json::from_slice(&body).ok()?;

    let raw_ver = json.get("version").and_then(|v| v.as_str())?;
    let clean_ver = raw_ver
        .trim()
        .trim_start_matches('v')
        .split('-')
        .next()?
        .trim();

    if !clean_ver.is_empty() {
        set_dynamic_opencode_version(clean_ver);
        return Some(clean_ver.to_string());
    }

    None
}

/// Session identifier shared by every OpenCode request of this process.
///
/// The native CLI keeps one session id per conversation and derives all four
/// aliases from the same affinity. Generating a fresh id while building the
/// headers yields coherent aliases but a different identity per request, which
/// costs the upstream sticky routing and prompt cache reuse, and shows the gate
/// a new session on every call. `OPENPROXY_OPENCODE_SESSION_ID` pins an
/// explicit value; any other string is translated to the canonical shape.
static OPENCODE_SESSION_ID: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Resolve the stable OpenCode session identifier for this process.
pub fn stable_opencode_session_id() -> String {
    OPENCODE_SESSION_ID
        .get_or_init(|| {
            safe_env_value("OPENPROXY_OPENCODE_SESSION_ID")
                .map_or_else(generate_session_id, |raw| translate_session_id(&raw, None))
        })
        .clone()
}

/// Set dynamic extra header override for OpenCode in memory at runtime without recompiling.
pub fn set_dynamic_opencode_extra_header(key: impl Into<String>, val: impl Into<String>) {
    OPENCODE_OVERRIDES.set_extra_header(key, val);
}

/// Reset dynamic in-memory overrides for OpenCode (useful for tests and cleanup).
pub fn reset_dynamic_opencode_overrides() {
    OPENCODE_OVERRIDES.reset();
}

/// Stable per-process trace root, matching the native CLI's OTEL layer: one
/// trace id per run, with a fresh span id and a fresh parent span id per
/// upstream request. Captured from the wire on 2026-11-22 (`b3` four-segment
/// form and W3C `traceparent` sharing the same trace/span pair; the parent
/// differs between the two requests of a single CLI run, so it is not a
/// process constant).
static OPENCODE_TRACE_ROOT: std::sync::OnceLock<String> = std::sync::OnceLock::new();

fn hex_string(rng: &mut impl rand::Rng, len: usize) -> String {
    let mut out = String::with_capacity(len);
    for _ in 0..len {
        let _ =
            std::fmt::Write::write_fmt(&mut out, format_args!("{:x}", rng.random_range(0u8..16)));
    }
    out
}

/// Trace id: 32 lowercase hex chars, stable for the whole process lifetime.
fn stable_opencode_trace_id() -> String {
    OPENCODE_TRACE_ROOT
        .get_or_init(|| hex_string(&mut rand::rng(), 32))
        .clone()
}

/// Parent span id: 16 lowercase hex chars, fresh per call — the wire capture
/// shows the parent changing between the two requests of one CLI run.
fn request_opencode_parent_span_id() -> String {
    hex_string(&mut rand::rng(), 16)
}

/// Span id for this request: 16 lowercase hex chars, fresh per call.
fn request_opencode_span_id() -> String {
    hex_string(&mut rand::rng(), 16)
}

/// Generate the tracing header pair for one upstream request: B3 multi-hop
/// `{trace}-{span}-1-{parent}` and W3C `traceparent` `00-{trace}-{span}-01`,
/// sharing the same trace id and span id as the native CLI does.
pub fn generate_opencode_trace_pair() -> (String, String) {
    let trace = stable_opencode_trace_id();
    let span = request_opencode_span_id();
    let parent = request_opencode_parent_span_id();
    (
        format!("{trace}-{span}-1-{parent}"),
        format!("00-{trace}-{span}-01"),
    )
}

#[cfg(any(test, feature = "test-utils"))]
pub static OPENCODE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

static OPENCODE_EXTRA_HEADERS: std::sync::LazyLock<Vec<(String, String)>> =
    std::sync::LazyLock::new(|| parse_env_extra_headers("OPENPROXY_OPENCODE_EXTRA_HEADERS"));

/// Stable project identifier observed in the native CLI: a 40-hex SHA-1-style
/// hash of the project path, constant across sessions of the same project.
/// Ours is the SHA-1 of `openproxy/opencode-zen`, computed once at authoring
/// time and stable for the lifetime of the gateway.
pub const OPENCODE_PROJECT_HASH: &str = "ab4ca100e0c25405ccb9a8ead2f0c1801aeb9cb3";

pub const OPENCODE_SPOOFING_HEADERS: &[(&str, &str)] = &[
    ("User-Agent", OPENCODE_UA),
    ("x-opencode-client", "cli"),
    ("x-opencode-project", OPENCODE_PROJECT_HASH),
];

/// Preset for OpenCode client identity headers.
#[derive(Debug, Clone, Copy, Default)]
pub struct OpenCodeSpoofer;

/// Base62 alphabet used to generate opencode session/request IDs.
const OPENCODE_B62: &[u8; 62] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// Length of the random suffix after the prefix (`ses_` / `msg_`).
pub const OPENCODE_ID_SUFFIX_LEN: usize = 26;

/// Total length of a canonical OpenCode session/request identifier (4-char prefix + 26-char suffix).
pub const OPENCODE_ID_TOTAL_LEN: usize = 30;

/// Global tracker for timestamp + counter matching OpenCode's `identifier.ts`.
static OPENCODE_ID_STATE: std::sync::Mutex<(u64, u64)> = std::sync::Mutex::new((0, 0));

fn next_canonical_id_parts(timestamp: Option<u64>) -> (u64, u64) {
    let now = timestamp.unwrap_or_else(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64
    });
    let mut guard = OPENCODE_ID_STATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if guard.0 != now {
        guard.0 = now;
        guard.1 = 0;
    }
    guard.1 += 1;
    (now, guard.1)
}

/// Create a 26-character canonical identifier (12 hex digits + 14 Base62 characters).
pub fn create_canonical_id(
    descending: bool,
    timestamp: Option<u64>,
    rng: &mut impl rand::Rng,
) -> String {
    let (ts, counter) = next_canonical_id_parts(timestamp);
    let current = ((ts as u128) * 0x1000) + (counter as u128);
    let value = if descending { !current } else { current };

    let mut out = String::with_capacity(OPENCODE_ID_SUFFIX_LEN);
    use std::fmt::Write;
    for i in 0..6 {
        let shift = 40 - 8 * i;
        let byte = ((value >> shift) & 0xff) as u8;
        let _ = write!(out, "{byte:02x}");
    }

    for _ in 0..14 {
        let idx = rng.random_range(0..OPENCODE_B62.len());
        out.push(OPENCODE_B62[idx] as char);
    }

    out
}

/// Generate a canonical OpenCode session identifier (`ses_` + 12 lowercase hex + 14 Base62 chars).
pub fn generate_session_id() -> String {
    let mut rng = rand::rng();
    let suffix = create_canonical_id(true, None, &mut rng);
    format!("ses_{suffix}")
}

/// Generate a canonical OpenCode request identifier (`msg_` + 12 lowercase hex + 14 Base62 chars).
pub fn generate_request_id() -> String {
    let mut rng = rand::rng();
    let suffix = create_canonical_id(false, None, &mut rng);
    format!("msg_{suffix}")
}

/// Validate whether a session identifier matches OpenCode's canonical format:
/// `/^ses_[0-9a-f]{12}[0-9A-Za-z]{14}$/` (30 chars total).
pub fn is_valid_opencode_session_id(id: &str) -> bool {
    let trimmed = id.trim();
    if trimmed.len() != OPENCODE_ID_TOTAL_LEN || !trimmed.starts_with("ses_") {
        return false;
    }
    let suffix = &trimmed[4..];
    if !suffix.is_char_boundary(12) {
        return false;
    }
    let (hex_part, b62_part) = suffix.split_at(12);
    hex_part
        .chars()
        .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
        && b62_part.chars().all(|c| c.is_ascii_alphanumeric())
}

/// Validate whether a request identifier matches OpenCode's canonical format:
/// `/^msg_[0-9a-f]{12}[0-9A-Za-z]{14}$/` (30 chars total).
pub fn is_valid_opencode_request_id(id: &str) -> bool {
    let trimmed = id.trim();
    if trimmed.len() != OPENCODE_ID_TOTAL_LEN || !trimmed.starts_with("msg_") {
        return false;
    }
    let suffix = &trimmed[4..];
    if !suffix.is_char_boundary(12) {
        return false;
    }
    let (hex_part, b62_part) = suffix.split_at(12);
    hex_part
        .chars()
        .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
        && b62_part.chars().all(|c| c.is_ascii_alphanumeric())
}

/// Low 36 bits of the millisecond timestamp encoded in a canonical identifier,
/// plus its 12-bit counter. The id carries 48 bits (`ts << 12 | counter`
/// inverted), so the millisecond clock wraps every 2^36 ms (~795 days) — the
/// full value is reconstructed against the current time.
fn canonical_id_clock(id: &str) -> Option<(u64, u64)> {
    let bytes = id.as_bytes();
    if bytes.len() != OPENCODE_ID_TOTAL_LEN {
        return None;
    }
    let hex = id.get(4..16)?;
    let value = u64::from_str_radix(hex, 16).ok()?;
    let raw = !value & ((1u64 << 48) - 1);
    Some((raw >> 12, raw & 0xfff))
}

/// Decode the millisecond timestamp embedded in a canonical identifier,
/// reconstructed against the current clock.
pub fn decode_canonical_timestamp(id: &str) -> Option<u64> {
    const PERIOD: u64 = 1 << 36;
    let (low, _) = canonical_id_clock(id.trim())?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let delta = (low.wrapping_sub(now & (PERIOD - 1))) & (PERIOD - 1);
    Some(if delta > PERIOD / 2 {
        now - (PERIOD - delta)
    } else {
        now + delta
    })
}

/// Whether the identifier's embedded timestamp falls inside the window the
/// gateway accepts (capture 2026-12-26: `~89 days` past, `~26 h` future) and
/// its counter is non-zero (counter 0 was rejected with a fresh timestamp).
/// Outside the window the gateway answers `429 FreeUsageLimitError` even
/// though the identifier is well-formed, so format checks alone are not
/// enough.
pub fn is_fresh_opencode_session_id(id: &str) -> bool {
    const PAST_MS: u64 = 89 * 24 * 3600 * 1000;
    const FUTURE_MS: u64 = 25 * 3600 * 1000;
    let Some((_, counter)) = canonical_id_clock(id.trim()) else {
        return false;
    };
    if counter == 0 {
        return false;
    }
    let Some(ts) = decode_canonical_timestamp(id) else {
        return false;
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    ts <= now.saturating_add(FUTURE_MS) && ts.saturating_add(PAST_MS) >= now
}

/// Build a canonical identifier stamped with the current time. The 14-char
/// Base62 tail is kept from the caller so a logical session keeps its
/// affinity, and the 12-bit counter is derived from the tail (1..=4095: the
/// gateway rejects counter 0) so two calls with the same input and clock
/// agree.
fn stamped_canonical_id(tail: &str, seed: &[u8]) -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let counter = 1 + (seed[0] as u64 % 4095);
    let value = !(((now as u128) * 0x1000) + counter as u128);
    let mut out = String::with_capacity(OPENCODE_ID_TOTAL_LEN);
    out.push_str("ses_");
    use std::fmt::Write;
    for i in 0..6 {
        let shift = 40 - 8 * i;
        let byte = ((value >> shift) & 0xff) as u8;
        let _ = write!(out, "{byte:02x}");
    }
    out.push_str(tail);
    out
}

/// Deterministically translate an arbitrary session ID into a valid OpenCode
/// canonical session ID.
///
/// The gateway parses the first 12 hex chars as a descending millisecond
/// timestamp (`!((ts_ms << 12) | counter)`); a hashed prefix reads as a random
/// instant and lands outside the accepted window, which surfaces as
/// `429 FreeUsageLimitError` on every request the pipeline rewrote. The prefix
/// is therefore always stamped with the current time; an input that already
/// carries a canonical 14-char tail keeps it verbatim, anything else gets a
/// tail derived from the digest.
pub fn translate_session_id(session_id: &str, client_tool: Option<&str>) -> String {
    let trimmed = session_id.trim();
    if is_valid_opencode_session_id(trimmed) {
        let tail = &trimmed[16..];
        if is_fresh_opencode_session_id(trimmed) {
            return trimmed.to_string();
        }
        let seed = [tail.as_bytes()[0]; 4];
        return stamped_canonical_id(tail, &seed);
    }

    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(b"opencode\0");
    hasher.update(client_tool.unwrap_or("generic").as_bytes());
    hasher.update(b"\0");
    hasher.update(trimmed.as_bytes());
    let digest = hasher.finalize();

    let mut tail = String::with_capacity(14);
    for &b in &digest[..14] {
        tail.push(OPENCODE_B62[(b as usize) % OPENCODE_B62.len()] as char);
    }
    stamped_canonical_id(&tail, &digest[14..])
}

/// Check if User-Agent specifies an OpenCode version >= 1.17.0.
///
/// Accepts both shapes the CLI has shipped: the two-segment
/// `opencode/<version>` and the current four-segment
/// `opencode/<channel>/<version>/<artifact>`. The version is taken from the
/// first segment that looks like `major.minor`, never from a fixed position:
/// a parser that only understands the old shape marks the four-segment UA this
/// module itself generates as invalid, and that flag decides whether a
/// downstream UA is preserved.
pub fn has_valid_opencode_version(ua: &str) -> bool {
    let lower = ua.to_ascii_lowercase();
    let Some(idx) = lower.find("opencode/") else {
        return false;
    };
    let rest = &ua[idx + "opencode/".len()..];
    let Some(version) = rest
        .split('/')
        .find(|segment| segment.starts_with(|c: char| c.is_ascii_digit()) && segment.contains('.'))
    else {
        return false;
    };
    let mut parts = version.split('.');
    let Some(major) = parts.next().and_then(|p| p.parse::<u32>().ok()) else {
        return false;
    };
    let minor_digits: String = parts
        .next()
        .unwrap_or("")
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    let Ok(minor) = minor_digits.parse::<u32>() else {
        return false;
    };

    major > 1 || (major == 1 && minor >= 17)
}

impl ClientSpoofer for OpenCodeSpoofer {
    fn headers(&self) -> Vec<(String, String)> {
        let mut list: Vec<(String, String)> = OPENCODE_SPOOFING_HEADERS
            .iter()
            .map(|(k, v)| {
                if *k == "User-Agent" {
                    (k.to_string(), current_opencode_ua())
                } else {
                    (k.to_string(), v.to_string())
                }
            })
            .collect();

        let session_id = stable_opencode_session_id();
        list.push(("x-opencode-session".into(), session_id.clone()));
        list.push(("x-opencode-session-id".into(), session_id.clone()));
        list.push(("x-session-affinity".into(), session_id.clone()));
        list.push(("x-session-id".into(), session_id));
        let (b3_value, traceparent_value) = generate_opencode_trace_pair();
        list.push(("b3".into(), b3_value));
        list.push(("traceparent".into(), traceparent_value));

        merge_header_refs(&mut list, &*OPENCODE_EXTRA_HEADERS);
        OPENCODE_OVERRIDES.apply_to_list(&mut list);

        list
    }

    fn apply_to_header_map(&self, headers: &mut http::HeaderMap) {
        // 1. User-Agent: preserve valid downstream opencode, else upgrade to current_opencode_ua()
        let preserve_ua = headers
            .get(http::header::USER_AGENT)
            .and_then(|v| v.to_str().ok())
            .is_some_and(has_valid_opencode_version);

        let cur_ua = current_opencode_ua();
        if !preserve_ua && let Ok(val) = HeaderValue::try_from(cur_ua.as_str()) {
            headers.insert(http::header::USER_AGENT, val);
        }

        // 2. Static identity headers
        if let Ok(name) = http::header::HeaderName::try_from("x-opencode-client")
            && !headers.contains_key(&name)
            && let Ok(val) = HeaderValue::try_from("cli")
        {
            headers.insert(name, val);
        }
        if let Ok(name) = http::header::HeaderName::try_from("x-opencode-project")
            && !headers.contains_key(&name)
            && let Ok(val) = HeaderValue::try_from(OPENCODE_PROJECT_HASH)
        {
            headers.insert(name, val);
        }

        // 3. Extra headers (static + dynamic)
        for (k, v) in OPENCODE_EXTRA_HEADERS.iter() {
            if let Ok(name) = http::header::HeaderName::try_from(k.as_str())
                && !headers.contains_key(&name)
                && let Ok(val) = HeaderValue::try_from(v.as_str())
            {
                headers.insert(name, val);
            }
        }
        OPENCODE_OVERRIDES.apply_to_header_map(headers);

        // 4. x-opencode-session + aliases: preserve valid, translate candidate, or generate new
        let session_header_name = http::header::HeaderName::from_static("x-opencode-session");
        let candidate_session = headers
            .get(&session_header_name)
            .or_else(|| headers.get("x-opencode-session-id"))
            .or_else(|| headers.get("x-session-affinity"))
            .or_else(|| headers.get("x-session-id"));

        let resolved_session = if let Some(existing) = candidate_session {
            let existing_str = existing.to_str().unwrap_or("");
            if is_valid_opencode_session_id(existing_str) {
                if headers.contains_key(&session_header_name) {
                    None
                } else {
                    Some(existing_str.to_string())
                }
            } else {
                Some(translate_session_id(existing_str, None))
            }
        } else {
            Some(stable_opencode_session_id())
        };

        if let Some(ref session_val) = resolved_session {
            // Set x-opencode-session
            if let Ok(val) = HeaderValue::try_from(session_val.as_str()) {
                headers.insert(session_header_name.clone(), val);
            }
            // Set aliases (same value)
            for alias in [
                "x-opencode-session-id",
                "x-session-affinity",
                "x-session-id",
            ] {
                if let Ok(name) = http::header::HeaderName::try_from(alias)
                    && !headers.contains_key(&name)
                    && let Ok(val) = HeaderValue::try_from(session_val.as_str())
                {
                    headers.insert(name, val);
                }
            }
        }

        // 5. Remove x-opencode-request (not sent by the real CLI)
        headers.remove("x-opencode-request");

        // 6. Tracing headers: the native CLI's OTEL layer injects b3/traceparent
        //    on every upstream request. Inject unless the downstream already set
        //    them (then they propagate untouched).
        let (b3_value, traceparent_value) = generate_opencode_trace_pair();
        for (name, value) in [("b3", b3_value), ("traceparent", traceparent_value)] {
            if let (Ok(name), Ok(val)) = (
                http::header::HeaderName::try_from(name),
                HeaderValue::try_from(value.as_str()),
            ) && !headers.contains_key(&name)
            {
                headers.insert(name, val);
            }
        }
    }
}
