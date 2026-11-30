use dashmap::DashMap;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

const MAX_CACHE_ENTRIES: usize = 4096;
const CACHE_TTL: Duration = Duration::from_secs(3600);

#[derive(Clone)]
struct CachedSignature {
    signature: String,
    inserted_at: Instant,
}

static THOUGHT_SIGNATURE_CACHE: LazyLock<DashMap<(String, String), CachedSignature>> =
    LazyLock::new(DashMap::new);

/// Sentinel signature accepted by Google's Gemini / Cloud Code backends when no
/// real cached thought signature is available for a synthetic or unsigned turn.
pub const SENTINEL_SIGNATURE: &str = "skip_thought_signature_validator";

pub fn is_real_thought_signature(sig: &str) -> bool {
    let trimmed = sig.trim();
    !trimmed.is_empty() && trimmed != SENTINEL_SIGNATURE
}

/// Strict predicate used by Gemini / Antigravity translators (`>= 50` bytes and
/// not [`SENTINEL_SIGNATURE`]).
pub fn is_real_signature(sig: &str) -> bool {
    sig.len() >= 50 && sig != SENTINEL_SIGNATURE
}

/// Backfill `thoughtSignature` on `functionCall` / `function_call` parts from
/// the in-memory signature cache, falling back to [`SENTINEL_SIGNATURE`] when
/// missing. When `strict_len` is `true`, existing signatures are validated with
/// [`is_real_signature`] and only absent fields receive the sentinel; when
/// `false`, [`is_real_thought_signature`] is used and blank strings also receive
/// the sentinel.
/// Derives a tenant/account isolation scope for [`THOUGHT_SIGNATURE_CACHE`].
pub fn scope_for_target(resolved_target: &openproxy_types::context::ResolvedTarget) -> String {
    format!(
        "{}:{}",
        resolved_target.target.provider_id,
        resolved_target.target.account_id.map_or(0, |id| id.0)
    )
}

pub fn backfill_function_call_thought_signatures(
    parts: &mut [serde_json::Value],
    strict_len: bool,
    scope: &str,
) {
    let real_check = if strict_len {
        is_real_signature
    } else {
        is_real_thought_signature
    };
    for part in parts {
        let has_fc = part.get("functionCall").is_some() || part.get("function_call").is_some();
        if !has_fc {
            continue;
        }
        let has_real_sig = part
            .get("thoughtSignature")
            .and_then(|s| s.as_str())
            .is_some_and(real_check);
        if has_real_sig {
            continue;
        }
        let fc_id = part
            .get("functionCall")
            .or_else(|| part.get("function_call"))
            .and_then(|fc| fc.get("id"))
            .and_then(|id| id.as_str());
        if let Some(cached) = fc_id.and_then(|id| get_cached_thought_signature_scoped(scope, id)) {
            part["thoughtSignature"] = serde_json::json!(cached);
        } else {
            let needs_sentinel = if strict_len {
                part.get("thoughtSignature").is_none()
            } else {
                part.get("thoughtSignature")
                    .and_then(|s| s.as_str())
                    .is_none_or(|s| s.trim().is_empty())
            };
            if needs_sentinel {
                part["thoughtSignature"] = serde_json::json!(SENTINEL_SIGNATURE);
            }
        }
    }
}

pub fn cache_thought_signature_scoped(scope: &str, call_id: &str, signature: &str) {
    let scope = scope.trim();
    let id = call_id.trim();
    let sig = signature.trim();
    if scope.is_empty() || id.is_empty() || !is_real_thought_signature(sig) {
        return;
    }

    let now = Instant::now();
    if THOUGHT_SIGNATURE_CACHE.len() >= MAX_CACHE_ENTRIES {
        THOUGHT_SIGNATURE_CACHE.retain(|_, v| now.duration_since(v.inserted_at) < CACHE_TTL);
        if THOUGHT_SIGNATURE_CACHE.len() >= MAX_CACHE_ENTRIES {
            let mut entries: Vec<((String, String), Instant)> = THOUGHT_SIGNATURE_CACHE
                .iter()
                .map(|entry| (entry.key().clone(), entry.value().inserted_at))
                .collect();
            entries.sort_unstable_by_key(|(_, inserted_at)| *inserted_at);
            let evict_count = (MAX_CACHE_ENTRIES / 4).min(entries.len());
            for (key, _) in entries.into_iter().take(evict_count) {
                THOUGHT_SIGNATURE_CACHE.remove(&key);
            }
        }
    }

    THOUGHT_SIGNATURE_CACHE.insert(
        (scope.to_string(), id.to_string()),
        CachedSignature {
            signature: sig.to_string(),
            inserted_at: now,
        },
    );
}

pub fn get_cached_thought_signature_scoped(scope: &str, call_id: &str) -> Option<String> {
    let scope = scope.trim();
    let id = call_id.trim();
    if scope.is_empty() || id.is_empty() {
        return None;
    }
    let key = (scope.to_string(), id.to_string());
    let now = Instant::now();
    if let Some(entry) = THOUGHT_SIGNATURE_CACHE.get(&key) {
        if now.duration_since(entry.inserted_at) < CACHE_TTL {
            return Some(entry.signature.clone());
        }
        drop(entry);
        THOUGHT_SIGNATURE_CACHE.remove(&key);
    }
    None
}

#[cfg(test)]
#[path = "../../tests/unit/adapters__thought_signature_cache.rs"]
mod tests;
