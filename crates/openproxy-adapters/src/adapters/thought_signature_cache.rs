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

static THOUGHT_SIGNATURE_CACHE: LazyLock<DashMap<String, CachedSignature>> =
    LazyLock::new(DashMap::new);

pub fn is_real_thought_signature(sig: &str) -> bool {
    let trimmed = sig.trim();
    !trimmed.is_empty() && trimmed != "skip_thought_signature_validator"
}

pub fn cache_thought_signature(call_id: &str, signature: &str) {
    let id = call_id.trim();
    let sig = signature.trim();
    if id.is_empty() || !is_real_thought_signature(sig) {
        return;
    }

    let now = Instant::now();
    if THOUGHT_SIGNATURE_CACHE.len() >= MAX_CACHE_ENTRIES {
        THOUGHT_SIGNATURE_CACHE.retain(|_, v| now.duration_since(v.inserted_at) < CACHE_TTL);
        if THOUGHT_SIGNATURE_CACHE.len() >= MAX_CACHE_ENTRIES {
            let to_remove: Vec<String> = THOUGHT_SIGNATURE_CACHE
                .iter()
                .take(MAX_CACHE_ENTRIES / 4)
                .map(|entry| entry.key().clone())
                .collect();
            for key in to_remove {
                THOUGHT_SIGNATURE_CACHE.remove(&key);
            }
        }
    }

    THOUGHT_SIGNATURE_CACHE.insert(
        id.to_string(),
        CachedSignature {
            signature: sig.to_string(),
            inserted_at: now,
        },
    );
}

pub fn get_cached_thought_signature(call_id: &str) -> Option<String> {
    let id = call_id.trim();
    if id.is_empty() {
        return None;
    }
    let now = Instant::now();
    if let Some(entry) = THOUGHT_SIGNATURE_CACHE.get(id) {
        if now.duration_since(entry.inserted_at) < CACHE_TTL {
            return Some(entry.signature.clone());
        }
        drop(entry);
        THOUGHT_SIGNATURE_CACHE.remove(id);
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
}
