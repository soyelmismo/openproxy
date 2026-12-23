//! Client session thread management for Anthropic Message Threads.
//!
//! Provides synthetic thread state tracking across conversation turns. When a client
//! (such as Hermes or gpthon) connects without native message-thread support, OpenProxy
//! can maintain the session prefix history and translate turns into `thread: { type: "create" }`
//! or `thread: { type: "continue", previous_message_id }`, slicing identical prefixes to reduce
//! upstream payload sizes and time-to-first-token (TTFT).

mod policy;
use dashmap::DashMap;
use openproxy_types::OpenAIMessage;
use openproxy_types::ids::{AccountId, ApiKeyId, ComboTargetId};
pub(crate) use policy::{apply_plan, route_key};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Idle TTL for an upstream server-side thread (Anthropic document states ~5 minutes / 300s).
/// We invalidate at 270 seconds (4.5 minutes) to avoid edge timeouts.
pub const THREAD_IDLE_TIMEOUT: Duration = Duration::from_secs(270);

/// Maximum number of active thread entries kept in memory.
pub const MAX_MESSAGE_THREAD_ENTRIES: usize = 10_000;

/// Maximum number of trailing message hashes stored per thread entry.
const MAX_CACHED_MESSAGE_HASHES: usize = 64;

/// Tenant- and upstream-account-scoped key for synthetic message threads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MessageThreadKey {
    pub api_key_id: ApiKeyId,
    pub account_id: Option<AccountId>,
    pub session_hash: u64,
}

impl MessageThreadKey {
    pub fn new(
        api_key_id: ApiKeyId,
        account_id: Option<AccountId>,
        canonical_session: impl AsRef<str>,
    ) -> Self {
        let mut hasher = DefaultHasher::new();
        canonical_session.as_ref().hash(&mut hasher);
        Self {
            api_key_id,
            account_id,
            session_hash: hasher.finish(),
        }
    }
}

/// Recorded state of an active synthetic conversation thread.
#[derive(Debug, Clone)]
pub struct ActiveThreadState {
    /// Pinned target ID to preserve target/account affinity.
    pub target_id: Option<ComboTargetId>,
    /// Last message ID returned by the upstream (e.g. `msg_01...` or synthetic turn id).
    pub last_message_id: String,
    /// Total number of messages included up to this turn.
    pub(crate) total_messages: usize,
    /// Sequential hash of `messages[0..offset]` when `total_messages > MAX_CACHED_MESSAGE_HASHES`.
    pub(crate) prefix_hash: u64,
    /// Trailing hashes (up to `MAX_CACHED_MESSAGE_HASHES`) of the messages included up to this turn.
    pub message_hashes: Vec<u64>,
    /// Monotonic timestamp of the latest activity.
    pub last_activity: Instant,
    /// Whether the server has indicated this thread must stay stateless.
    pub degraded_to_stateless: bool,
}

/// Registry mapping tenant-scoped session keys to active synthetic thread state.
#[derive(Clone)]
pub struct MessageThreadRegistry {
    entries: Arc<DashMap<MessageThreadKey, ActiveThreadState>>,
    max_entries: usize,
}

impl Default for MessageThreadRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl MessageThreadRegistry {
    pub fn new() -> Self {
        Self::with_max_entries(MAX_MESSAGE_THREAD_ENTRIES)
    }

    pub fn with_max_entries(max_entries: usize) -> Self {
        Self {
            entries: Arc::new(DashMap::with_shard_amount(32)),
            max_entries,
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Computes a 64-bit content hash of an OpenAI-shaped message for prefix comparison.
    pub fn hash_message(msg: &OpenAIMessage) -> u64 {
        let mut hasher = DefaultHasher::new();
        msg.role.hash(&mut hasher);
        msg.content.hash(&mut hasher);
        msg.name.hash(&mut hasher);
        msg.tool_calls.hash(&mut hasher);
        msg.tool_call_id.hash(&mut hasher);
        for (name, value) in &msg.extra {
            name.hash(&mut hasher);
            value.hash(&mut hasher);
        }
        hasher.finish()
    }

    /// Computes a sequential 64-bit hash over `messages` without heap allocation.
    fn hash_message_prefix(messages: &[OpenAIMessage]) -> u64 {
        let mut hasher = DefaultHasher::new();
        messages.len().hash(&mut hasher);
        for msg in messages {
            Self::hash_message(msg).hash(&mut hasher);
        }
        hasher.finish()
    }

    /// Evaluates whether the current request matches an active cached thread prefix.
    /// Returns either:
    /// - `Some((previous_message_id, slice_from))` if continuation is valid.
    /// - `None` if a new thread should be created or request should remain stateless.
    pub fn plan_continuation(
        &self,
        key: &MessageThreadKey,
        messages: &[OpenAIMessage],
    ) -> Option<(String, usize)> {
        let entry = self.entries.get(key)?;
        if entry.degraded_to_stateless || entry.last_activity.elapsed() >= THREAD_IDLE_TIMEOUT {
            return None;
        }

        let cached_hashes = &entry.message_hashes;
        let total_cached = entry.total_messages;

        // Continuation is only possible if current messages strictly extend cached messages.
        if cached_hashes.is_empty()
            || total_cached < cached_hashes.len()
            || messages.len() <= total_cached
        {
            return None;
        }

        let offset = total_cached - cached_hashes.len();
        if offset > 0 && Self::hash_message_prefix(&messages[..offset]) != entry.prefix_hash {
            return None;
        }
        let matches_suffix = messages[offset..total_cached]
            .iter()
            .zip(cached_hashes.iter())
            .all(|(msg, &expected_hash)| Self::hash_message(msg) == expected_hash);
        if !matches_suffix {
            return None;
        }

        Some((entry.last_message_id.clone(), total_cached))
    }

    fn claim(&self, key: &MessageThreadKey, messages: &[OpenAIMessage]) -> Option<(String, usize)> {
        let plan = self.plan_continuation(key, messages)?;
        if !matches!(messages.get(plan.1)?.role.as_str(), "user" | "tool") {
            return None;
        }
        self.entries
            .remove_if(key, |_, e| {
                e.last_message_id == plan.0 && !e.degraded_to_stateless
            })
            .map(|_| plan)
    }

    /// Records or updates the state of a thread following a successful upstream response,
    /// enforcing `max_entries` via expiry pruning and oldest-activity eviction.
    pub fn record_success(
        &self,
        key: MessageThreadKey,
        target_id: Option<ComboTargetId>,
        messages: &[OpenAIMessage],
        response_message_id: &str,
    ) {
        self.record_turn(key, target_id, messages, None, response_message_id);
    }

    pub(crate) fn record_turn(
        &self,
        key: MessageThreadKey,
        target_id: Option<ComboTargetId>,
        messages: &[OpenAIMessage],
        reply: Option<&OpenAIMessage>,
        response_message_id: &str,
    ) {
        if self.max_entries == 0 {
            return;
        }
        if !self.entries.contains_key(&key) && self.entries.len() >= self.max_entries {
            self.prune_expired();
            if self.entries.len() >= self.max_entries {
                self.evict_oldest_to_fit();
            }
        }

        let total_messages = messages.len() + usize::from(reply.is_some());
        let start = total_messages.saturating_sub(MAX_CACHED_MESSAGE_HASHES);
        let prefix_hash = if start > 0 {
            Self::hash_message_prefix(&messages[..start])
        } else {
            0
        };
        let hashes: Vec<u64> = messages[start..]
            .iter()
            .chain(reply)
            .map(Self::hash_message)
            .collect();

        self.entries.insert(
            key,
            ActiveThreadState {
                target_id,
                last_message_id: response_message_id.to_string(),
                total_messages,
                prefix_hash,
                message_hashes: hashes,
                last_activity: Instant::now(),
                degraded_to_stateless: response_message_id.is_empty(),
            },
        );
    }

    /// Removes entries whose `last_activity` has exceeded `THREAD_IDLE_TIMEOUT`.
    pub fn prune_expired(&self) -> usize {
        let mut pruned = 0;
        self.entries.retain(|_, v| {
            if v.last_activity.elapsed() < THREAD_IDLE_TIMEOUT {
                true
            } else {
                pruned += 1;
                false
            }
        });
        if self.entries.len().saturating_mul(4) < self.entries.capacity() {
            self.entries.shrink_to_fit();
        }
        pruned
    }

    /// Evicts the least-recently-active entries so the map stays strictly within `max_entries`.
    fn evict_oldest_to_fit(&self) {
        crate::session_affinity::evict_oldest_dashmap_entries(
            &self.entries,
            self.max_entries,
            |entry| entry.last_activity,
        );
        if self.entries.len().saturating_mul(4) < self.entries.capacity() {
            self.entries.shrink_to_fit();
        }
    }

    pub fn should_opt_in_synthetic_threads(&self, key: &MessageThreadKey) -> bool {
        let entry = self.entries.get(key);
        entry.is_none_or(|e| {
            !e.degraded_to_stateless || e.last_activity.elapsed() >= THREAD_IDLE_TIMEOUT
        })
    }

    /// Clears or invalidates an active thread on mismatch, reset, or expiration.
    pub fn invalidate(&self, key: &MessageThreadKey) {
        self.entries.remove(key);
    }

    /// Temporarily disable threads for this route and session, even if create failed.
    pub fn mark_stateless(&self, key: &MessageThreadKey) {
        self.record_success(*key, None, &[], "");
    }
}

pub(crate) fn resolve_synthetic_thread_plan<'a>(
    ctx: &'a crate::context::PipelineContext,
    target_format: openproxy_types::TargetFormat,
    messages_ref: &'a [openproxy_types::OpenAIMessage],
) -> (
    &'a [openproxy_types::OpenAIMessage],
    Option<serde_json::Value>,
) {
    let Some(rt) = ctx.current_target.as_ref() else {
        return (messages_ref, None);
    };
    let Some(key) = route_key(&ctx.req, &rt.target, &rt.model, target_format) else {
        return (messages_ref, None);
    };
    if !ctx
        .pipeline
        .message_threads
        .should_opt_in_synthetic_threads(&key)
    {
        return (messages_ref, None);
    }

    // A continuation consumes its parent. Never hand it to two parallel requests.
    if let Some((prev_msg_id, slice_from)) = ctx.pipeline.message_threads.claim(&key, messages_ref)
    {
        tracing::debug!(
            target_id = rt.target.id.0,
            skipped = slice_from,
            delta = messages_ref.len() - slice_from,
            "message thread continue"
        );
        return (
            &messages_ref[slice_from..],
            Some(serde_json::json!({"type":"continue","previous_message_id":prev_msg_id})),
        );
    }
    tracing::debug!(target_id = rt.target.id.0, "message thread create");
    (messages_ref, Some(serde_json::json!({"type":"create"})))
}

#[cfg(test)]
#[path = "../tests/unit/message_threads.rs"]
mod tests;
