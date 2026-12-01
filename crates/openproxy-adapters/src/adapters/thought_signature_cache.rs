use dashmap::DashMap;
use std::borrow::Borrow;
use std::hash::{Hash, Hasher};
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const MAX_CACHE_ENTRIES: usize = 1024;
const MAX_CACHE_BYTES: usize = 12 * 1024 * 1024;
const CACHE_EVICT_BATCH: usize = 256;
const CACHE_TTL: Duration = Duration::from_secs(3600);

#[derive(Clone, Debug)]
struct CacheKey {
    scope: Box<str>,
    call_id: Box<str>,
}

impl CacheKey {
    fn new(scope: &str, call_id: &str) -> Self {
        Self {
            scope: Box::from(scope),
            call_id: Box::from(call_id),
        }
    }

    fn key_bytes(&self) -> usize {
        self.scope.len().saturating_add(self.call_id.len())
    }
}

trait CacheKeyPair {
    fn pair(&self) -> (&str, &str);
}

impl CacheKeyPair for CacheKey {
    fn pair(&self) -> (&str, &str) {
        (&self.scope, &self.call_id)
    }
}

impl CacheKeyPair for (&str, &str) {
    fn pair(&self) -> (&str, &str) {
        *self
    }
}

impl PartialEq for CacheKey {
    fn eq(&self, other: &Self) -> bool {
        self.pair() == other.pair()
    }
}

impl Eq for CacheKey {}

impl Hash for CacheKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.pair().hash(state);
    }
}

impl PartialEq for dyn CacheKeyPair + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.pair() == other.pair()
    }
}

impl Eq for dyn CacheKeyPair + '_ {}

impl Hash for dyn CacheKeyPair + '_ {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.pair().hash(state);
    }
}

impl<'a> Borrow<dyn CacheKeyPair + 'a> for CacheKey {
    fn borrow(&self) -> &(dyn CacheKeyPair + 'a) {
        self
    }
}

#[derive(Clone)]
struct CachedSignature {
    signature: Box<str>,
    inserted_at: Instant,
}

static THOUGHT_SIGNATURE_CACHE: LazyLock<DashMap<CacheKey, CachedSignature>> =
    LazyLock::new(|| DashMap::with_shard_amount(16));
static THOUGHT_SIGNATURE_BYTES: AtomicUsize = AtomicUsize::new(0);
static THOUGHT_SIGNATURE_EVICTING: AtomicBool = AtomicBool::new(false);

struct EvictGuard;

impl Drop for EvictGuard {
    fn drop(&mut self) {
        THOUGHT_SIGNATURE_EVICTING.store(false, Ordering::Release);
    }
}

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

/// Derives a tenant/account isolation scope for [`THOUGHT_SIGNATURE_CACHE`].
pub fn scope_for_target(resolved_target: &openproxy_types::context::ResolvedTarget) -> String {
    format!(
        "{}:{}",
        resolved_target.target.provider_id,
        resolved_target.target.account_id.map_or(0, |id| id.0)
    )
}

/// Backfill `thoughtSignature` on `functionCall` / `function_call` parts from
/// the in-memory signature cache, falling back to [`SENTINEL_SIGNATURE`] when
/// missing. When `strict_len` is `true`, existing signatures are validated with
/// [`is_real_signature`] and only absent fields receive the sentinel; when
/// `false`, [`is_real_thought_signature`] is used and blank strings also receive
/// the sentinel.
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

fn evict_if_needed(now: Instant, incoming_bytes: usize) {
    if THOUGHT_SIGNATURE_CACHE.len() < MAX_CACHE_ENTRIES
        && THOUGHT_SIGNATURE_BYTES
            .load(Ordering::Relaxed)
            .saturating_add(incoming_bytes)
            <= MAX_CACHE_BYTES
    {
        return;
    }
    if THOUGHT_SIGNATURE_EVICTING
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        return;
    }
    let _guard = EvictGuard;

    let mut kept = 0usize;
    let mut kept_bytes = 0usize;
    THOUGHT_SIGNATURE_CACHE.retain(|k, v| {
        let alive = now.saturating_duration_since(v.inserted_at) < CACHE_TTL;
        if alive {
            kept += 1;
            kept_bytes = kept_bytes.saturating_add(k.key_bytes().saturating_add(v.signature.len()));
        }
        alive
    });

    if kept >= MAX_CACHE_ENTRIES || kept_bytes.saturating_add(incoming_bytes) > MAX_CACHE_BYTES {
        let mut entries: Vec<(Instant, CacheKey, usize)> = THOUGHT_SIGNATURE_CACHE
            .iter()
            .map(|entry| {
                let bytes = entry
                    .key()
                    .key_bytes()
                    .saturating_add(entry.value().signature.len());
                (entry.value().inserted_at, entry.key().clone(), bytes)
            })
            .collect();
        let total = entries.len();
        if total > 0 {
            let batch = CACHE_EVICT_BATCH.min(total);
            if batch < total {
                entries.select_nth_unstable_by_key(batch - 1, |(ts, _, _)| *ts);
            }
            for (_, key, bytes) in entries.iter().take(batch) {
                if THOUGHT_SIGNATURE_CACHE.remove(key).is_some() {
                    kept = kept.saturating_sub(1);
                    kept_bytes = kept_bytes.saturating_sub(*bytes);
                }
            }
            // If byte budget is still exceeded by large payloads, evict remaining oldest entries.
            if kept_bytes.saturating_add(incoming_bytes) > MAX_CACHE_BYTES && batch < total {
                let tail = &mut entries[batch..];
                tail.sort_unstable_by_key(|(ts, _, _)| *ts);
                for (_, key, bytes) in tail.iter() {
                    if kept_bytes.saturating_add(incoming_bytes) <= MAX_CACHE_BYTES {
                        break;
                    }
                    if THOUGHT_SIGNATURE_CACHE.remove(key).is_some() {
                        kept = kept.saturating_sub(1);
                        kept_bytes = kept_bytes.saturating_sub(*bytes);
                    }
                }
            }
        }
    }

    THOUGHT_SIGNATURE_BYTES.store(kept_bytes, Ordering::Relaxed);
    if kept.saturating_mul(4) < THOUGHT_SIGNATURE_CACHE.capacity() {
        THOUGHT_SIGNATURE_CACHE.shrink_to_fit();
    }
}

pub fn cache_thought_signature_scoped(scope: &str, call_id: &str, signature: &str) {
    let scope = scope.trim();
    let id = call_id.trim();
    let sig = signature.trim();
    if scope.is_empty() || id.is_empty() || !is_real_thought_signature(sig) {
        return;
    }
    let entry_bytes = scope
        .len()
        .saturating_add(id.len())
        .saturating_add(sig.len());
    if entry_bytes > MAX_CACHE_BYTES {
        return;
    }

    let now = Instant::now();
    evict_if_needed(now, entry_bytes);

    let key = CacheKey::new(scope, id);
    let key_bytes = key.key_bytes();
    let prev = THOUGHT_SIGNATURE_CACHE.insert(
        key,
        CachedSignature {
            signature: Box::from(sig),
            inserted_at: now,
        },
    );
    if let Some(old) = prev {
        let old_bytes = key_bytes.saturating_add(old.signature.len());
        let _ = THOUGHT_SIGNATURE_BYTES.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |cur| {
            Some(cur.saturating_sub(old_bytes).saturating_add(entry_bytes))
        });
    } else {
        THOUGHT_SIGNATURE_BYTES.fetch_add(entry_bytes, Ordering::Relaxed);
    }
}

pub fn get_cached_thought_signature_scoped(scope: &str, call_id: &str) -> Option<String> {
    let scope = scope.trim();
    let id = call_id.trim();
    if scope.is_empty() || id.is_empty() {
        return None;
    }
    let pair = (scope, id);
    let key_ref: &dyn CacheKeyPair = &pair;
    let now = Instant::now();
    if let Some(entry) = THOUGHT_SIGNATURE_CACHE.get(key_ref) {
        if now.saturating_duration_since(entry.inserted_at) < CACHE_TTL {
            return Some(entry.signature.as_ref().to_owned());
        }
        drop(entry);
        if let Some((removed_key, removed_val)) = THOUGHT_SIGNATURE_CACHE.remove(key_ref) {
            let removed_bytes = removed_key
                .key_bytes()
                .saturating_add(removed_val.signature.len());
            let _ =
                THOUGHT_SIGNATURE_BYTES.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |cur| {
                    Some(cur.saturating_sub(removed_bytes))
                });
        }
    }
    None
}

#[cfg(test)]
#[path = "../../tests/unit/adapters__thought_signature_cache.rs"]
mod tests;
