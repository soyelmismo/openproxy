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

pub fn is_real_thought_signature(sig: &str) -> bool {
    let trimmed = sig.trim();
    !trimmed.is_empty() && trimmed != "skip_thought_signature_validator"
}

pub fn cache_thought_signature(call_id: &str, signature: &str) {
    cache_thought_signature_scoped("", call_id, signature);
}

pub fn cache_thought_signature_scoped(scope: &str, call_id: &str, signature: &str) {
    let scope = scope.trim();
    let id = call_id.trim();
    let sig = signature.trim();
    if id.is_empty() || !is_real_thought_signature(sig) {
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

pub fn get_cached_thought_signature(call_id: &str) -> Option<String> {
    get_cached_thought_signature_scoped("", call_id)
}

pub fn get_cached_thought_signature_scoped(scope: &str, call_id: &str) -> Option<String> {
    let scope = scope.trim();
    let id = call_id.trim();
    if id.is_empty() {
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
mod tests {
    use super::*;

    #[test]
    fn roundtrip_real_signature_and_reject_sentinel() {
        let id = "call_test_sig_cache_1";
        cache_thought_signature(id, "skip_thought_signature_validator");
        assert!(get_cached_thought_signature(id).is_none());

        cache_thought_signature(id, "real_sig_abc123");
        assert_eq!(
            get_cached_thought_signature(id).as_deref(),
            Some("real_sig_abc123")
        );
    }

    #[test]
    fn eviction_removes_oldest_entries_and_preserves_newest() {
        let now = Instant::now();
        // Insert an old entry and a brand-new entry directly to test oldest-first eviction
        let old_key = "call_evict_test_oldest";
        let new_key = "call_evict_test_newest";
        THOUGHT_SIGNATURE_CACHE.insert(
            (String::new(), old_key.to_string()),
            CachedSignature {
                signature: "old_sig_value_12345".to_string(),
                inserted_at: now.checked_sub(Duration::from_secs(1800)).unwrap_or(now),
            },
        );
        // Fill up to MAX_CACHE_ENTRIES with intermediate timestamps
        let mut temp_keys = Vec::new();
        let current_len = THOUGHT_SIGNATURE_CACHE.len();
        let needed = MAX_CACHE_ENTRIES.saturating_sub(current_len);
        for i in 0..needed {
            let k = (String::new(), format!("call_evict_filler_{i}"));
            THOUGHT_SIGNATURE_CACHE.insert(
                k.clone(),
                CachedSignature {
                    signature: format!("filler_sig_{i}"),
                    inserted_at: now.checked_sub(Duration::from_secs(600)).unwrap_or(now),
                },
            );
            temp_keys.push(k);
        }

        // Inserting a new signature at capacity triggers oldest-first eviction
        cache_thought_signature(new_key, "newest_sig_value_99999");

        assert!(
            get_cached_thought_signature(old_key).is_none(),
            "oldest entry must be evicted first"
        );
        assert_eq!(
            get_cached_thought_signature(new_key).as_deref(),
            Some("newest_sig_value_99999"),
            "newly inserted entry must be preserved"
        );

        // Cleanup test entries
        THOUGHT_SIGNATURE_CACHE.remove(&(String::new(), new_key.to_string()));
        for k in temp_keys {
            THOUGHT_SIGNATURE_CACHE.remove(&k);
        }
    }
}
