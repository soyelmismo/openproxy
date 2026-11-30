use dashmap::DashMap;
use openproxy_types::ids::{ApiKeyId, ComboId, ComboTargetId};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::time::{Duration, Instant};

pub const DEFAULT_SESSION_AFFINITY_TTL: Duration = Duration::from_secs(900); // 15 minutes
pub const MAX_SESSION_AFFINITY_ENTRIES: usize = 10_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SessionAffinityKey {
    pub api_key_id: Option<ApiKeyId>,
    pub session_hash: u64,
    pub combo_id: ComboId,
}

#[derive(Clone, Copy, Debug)]
pub struct SessionAffinityEntry {
    pub target_id: ComboTargetId,
    pub expires_at: Instant,
}

pub struct SessionAffinityRegistry {
    entries: DashMap<SessionAffinityKey, SessionAffinityEntry>,
    max_entries: usize,
}

impl Default for SessionAffinityRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionAffinityRegistry {
    pub fn new() -> Self {
        Self::with_capacity_limit(MAX_SESSION_AFFINITY_ENTRIES)
    }

    pub fn with_capacity_limit(max_entries: usize) -> Self {
        Self {
            entries: DashMap::new(),
            max_entries,
        }
    }

    /// Extract a 64-bit session fingerprint hash, by priority: explicit
    /// headers (`x-session-id`, `x-conversation-id`, `x-thread-id`), then
    /// `req.openai_request.user`, then a hash of the root non-system user
    /// message. `None` if no session identity or valid message exists.
    pub fn extract_session_hash(req: &crate::PipelineRequest) -> Option<u64> {
        for header_key in &["x-session-id", "x-conversation-id", "x-thread-id"] {
            if let Some(val) = req.request_headers.get(*header_key) {
                let trimmed = val.trim();
                if !trimmed.is_empty() {
                    let mut hasher = DefaultHasher::new();
                    trimmed.hash(&mut hasher);
                    return Some(hasher.finish());
                }
            }
        }

        if let Some(ref user) = req.openai_request.user {
            let trimmed = user.trim();
            if !trimmed.is_empty() {
                let mut hasher = DefaultHasher::new();
                trimmed.hash(&mut hasher);
                return Some(hasher.finish());
            }
        }

        // Root user prompt: invariant across a multi-turn agent/chat session.
        for msg in &req.openai_request.messages {
            if msg.role == "user" {
                let text = msg.extract_text_cow();
                let trimmed = text.trim();
                if !trimmed.is_empty() {
                    let mut hasher = DefaultHasher::new();
                    trimmed.hash(&mut hasher);
                    return Some(hasher.finish());
                }
            }
        }

        None
    }

    /// Check if the request explicitly asks to reset session affinity.
    pub fn should_reset(req: &crate::PipelineRequest) -> bool {
        req.request_headers
            .get("x-openproxy-reset-affinity")
            .is_some_and(|v| v.eq_ignore_ascii_case("true") || v == "1")
            || req
                .request_headers
                .get("x-route")
                .is_some_and(|v| v.eq_ignore_ascii_case("force") || v.eq_ignore_ascii_case("reset"))
    }

    /// Get the pinned target for a given session key, extending its TTL if valid.
    pub fn get(&self, key: SessionAffinityKey) -> Option<ComboTargetId> {
        let now = Instant::now();
        if let Some(mut entry) = self.entries.get_mut(&key)
            && entry.expires_at > now
        {
            entry.expires_at = now + DEFAULT_SESSION_AFFINITY_TTL;
            return Some(entry.target_id);
        }
        self.entries.remove(&key);
        None
    }

    /// Set or update the pinned target for a session key, enforcing `max_entries`.
    pub fn set(&self, key: SessionAffinityKey, target_id: ComboTargetId) {
        if self.max_entries == 0 {
            return;
        }
        let now = Instant::now();
        if !self.entries.contains_key(&key) && self.entries.len() >= self.max_entries {
            self.prune();
            if self.entries.len() >= self.max_entries {
                self.evict_oldest_to_fit();
            }
        }
        self.entries.insert(
            key,
            SessionAffinityEntry {
                target_id,
                expires_at: now + DEFAULT_SESSION_AFFINITY_TTL,
            },
        );
    }

    /// Evict the soonest-expiring entries so the map stays strictly within `max_entries`.
    fn evict_oldest_to_fit(&self) {
        evict_oldest_dashmap_entries(&self.entries, self.max_entries, |entry| entry.expires_at);
    }

    /// Invalidate an affinity entry (e.g. if the target became unhealthy).
    pub fn invalidate(&self, key: &SessionAffinityKey) {
        self.entries.remove(key);
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Prune expired entries to keep memory bounded.
    pub fn prune(&self) -> usize {
        let now = Instant::now();
        let mut pruned = 0;
        self.entries.retain(|_, v| {
            if v.expires_at > now {
                true
            } else {
                pruned += 1;
                false
            }
        });
        pruned
    }
}

/// Evicts the entries with the smallest timestamp from a `DashMap` so inserting
/// one more entry keeps `map.len() <= max_entries`.
///
/// Collects owned keys and drops all `DashMap` shard read guards before calling
/// `remove`, preventing intra-shard deadlocks.
pub(crate) fn evict_oldest_dashmap_entries<K, V, F>(
    map: &DashMap<K, V>,
    max_entries: usize,
    timestamp: F,
) where
    K: Eq + std::hash::Hash + Clone,
    F: Fn(&V) -> Instant,
{
    let excess = map.len().saturating_sub(max_entries) + 1;
    let evict_count = excess.max((max_entries / 10).max(1));
    let mut candidates: Vec<(K, Instant)> = map
        .iter()
        .map(|entry| (entry.key().clone(), timestamp(entry.value())))
        .collect();
    if candidates.len() > evict_count {
        candidates.select_nth_unstable_by_key(evict_count, |(_, ts)| *ts);
        candidates.truncate(evict_count);
    }
    for (key, _) in candidates {
        map.remove(&key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_session_affinity_lifecycle() {
        let registry = SessionAffinityRegistry::new();
        let key = SessionAffinityKey {
            api_key_id: Some(ApiKeyId(1)),
            session_hash: 12345,
            combo_id: ComboId(505),
        };
        let target = ComboTargetId(5368);

        assert_eq!(registry.get(key), None);

        registry.set(key, target);
        assert_eq!(registry.get(key), Some(target));

        registry.invalidate(&key);
        assert_eq!(registry.get(key), None);
    }

    #[test]
    fn test_session_affinity_isolates_tenants() {
        let registry = SessionAffinityRegistry::new();
        let tenant_a = SessionAffinityKey {
            api_key_id: Some(ApiKeyId(10)),
            session_hash: 42,
            combo_id: ComboId(505),
        };
        let tenant_b = SessionAffinityKey {
            api_key_id: Some(ApiKeyId(20)),
            session_hash: 42,
            combo_id: ComboId(505),
        };

        registry.set(tenant_a, ComboTargetId(100));
        registry.set(tenant_b, ComboTargetId(200));

        assert_eq!(registry.get(tenant_a), Some(ComboTargetId(100)));
        assert_eq!(registry.get(tenant_b), Some(ComboTargetId(200)));

        registry.invalidate(&tenant_a);
        assert_eq!(registry.get(tenant_a), None);
        assert_eq!(registry.get(tenant_b), Some(ComboTargetId(200)));
    }

    #[test]
    fn test_session_affinity_enforces_capacity_bound() {
        let registry = SessionAffinityRegistry::with_capacity_limit(8);
        for i in 0..32u64 {
            let key = SessionAffinityKey {
                api_key_id: Some(ApiKeyId(1)),
                session_hash: i,
                combo_id: ComboId(505),
            };
            registry.set(key, ComboTargetId(i as i64));
            assert!(
                registry.len() <= 8,
                "registry exceeded capacity bound: {}",
                registry.len()
            );
        }
        let newest = SessionAffinityKey {
            api_key_id: Some(ApiKeyId(1)),
            session_hash: 31,
            combo_id: ComboId(505),
        };
        assert_eq!(registry.get(newest), Some(ComboTargetId(31)));
    }
}
