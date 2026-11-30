//! Client session thread management for Anthropic Message Threads.
//!
//! Provides synthetic thread state tracking across conversation turns. When a client
//! (such as Hermes or gpthon) connects without native message-thread support, OpenProxy
//! can maintain the session prefix history and translate turns into `thread: { type: "create" }`
//! or `thread: { type: "continue", previous_message_id }`, slicing identical prefixes to reduce
//! upstream payload sizes and time-to-first-token (TTFT).

use dashmap::DashMap;
use openproxy_types::OpenAIMessage;
use openproxy_types::ids::{AccountId, ApiKeyId, ComboTargetId};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Idle TTL for an upstream server-side thread (Anthropic document states ~5 minutes / 300s).
/// We invalidate at 270 seconds (4.5 minutes) to avoid edge timeouts.
pub const THREAD_IDLE_TIMEOUT: Duration = Duration::from_secs(270);

/// Maximum number of active thread entries kept in memory.
pub const MAX_MESSAGE_THREAD_ENTRIES: usize = 10_000;

/// Tenant- and upstream-account-scoped key for synthetic message threads.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MessageThreadKey {
    pub api_key_id: ApiKeyId,
    pub account_id: Option<AccountId>,
    pub canonical_session: String,
}

impl MessageThreadKey {
    pub fn new(
        api_key_id: ApiKeyId,
        account_id: Option<AccountId>,
        canonical_session: impl Into<String>,
    ) -> Self {
        Self {
            api_key_id,
            account_id,
            canonical_session: canonical_session.into(),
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
    /// Hashes of the messages included up to this turn.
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
            entries: Arc::new(DashMap::new()),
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
        openproxy_types::extract_content_text(&msg.content).hash(&mut hasher);
        if let Some(tool_calls) = &msg.tool_calls {
            for tc in tool_calls {
                if let Some(s) = tc.as_str() {
                    s.hash(&mut hasher);
                } else {
                    serde_json::to_string(tc)
                        .unwrap_or_default()
                        .hash(&mut hasher);
                }
            }
        }
        if let Some(id) = &msg.tool_call_id {
            id.hash(&mut hasher);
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
        if entry.degraded_to_stateless {
            return None;
        }

        if entry.last_activity.elapsed() >= THREAD_IDLE_TIMEOUT {
            drop(entry);
            self.entries.remove(key);
            return None;
        }

        let current_hashes: Vec<u64> = messages.iter().map(Self::hash_message).collect();
        let cached_hashes = &entry.message_hashes;

        // Continuation is only possible if current messages strictly extend cached messages.
        if cached_hashes.is_empty() || current_hashes.len() <= cached_hashes.len() {
            return None;
        }

        // Check that cached_hashes is an exact prefix of current_hashes.
        if current_hashes[..cached_hashes.len()] != cached_hashes[..] {
            return None;
        }

        Some((entry.last_message_id.clone(), cached_hashes.len()))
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
        if self.max_entries == 0 {
            return;
        }
        if !self.entries.contains_key(&key) && self.entries.len() >= self.max_entries {
            self.prune_expired();
            if self.entries.len() >= self.max_entries {
                self.evict_oldest_to_fit();
            }
        }

        let hashes: Vec<u64> = messages.iter().map(Self::hash_message).collect();

        self.entries.insert(
            key,
            ActiveThreadState {
                target_id,
                last_message_id: response_message_id.to_string(),
                message_hashes: hashes,
                last_activity: Instant::now(),
                degraded_to_stateless: false,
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
        pruned
    }

    /// Evicts the least-recently-active entries so the map stays strictly within `max_entries`.
    fn evict_oldest_to_fit(&self) {
        let excess = self.entries.len().saturating_sub(self.max_entries) + 1;
        let evict_count = excess.max((self.max_entries / 10).max(1));
        let mut candidates: Vec<(MessageThreadKey, Instant)> = self
            .entries
            .iter()
            .map(|entry| (entry.key().clone(), entry.value().last_activity))
            .collect();
        if candidates.len() > evict_count {
            candidates.select_nth_unstable_by_key(evict_count, |(_, ts)| *ts);
            candidates.truncate(evict_count);
        }
        for (key, _) in candidates {
            self.entries.remove(&key);
        }
    }

    pub fn should_opt_in_synthetic_threads(&self, key: &MessageThreadKey) -> bool {
        let entry = self.entries.get(key);
        entry.is_none_or(|e| !e.degraded_to_stateless)
    }

    /// Clears or invalidates an active thread on mismatch, reset, or expiration.
    pub fn invalidate(&self, key: &MessageThreadKey) {
        self.entries.remove(key);
    }

    /// Marks a thread as permanently degraded to stateless for the rest of this session.
    pub fn mark_stateless(&self, key: &MessageThreadKey) {
        if let Some(mut entry) = self.entries.get_mut(key) {
            entry.degraded_to_stateless = true;
        }
    }
}

pub(crate) fn resolve_synthetic_thread_plan<'a>(
    ctx: &'a crate::context::PipelineContext,
    target_format: openproxy_types::TargetFormat,
    adapter_id: &str,
    messages_ref: &'a [openproxy_types::OpenAIMessage],
) -> (
    &'a [openproxy_types::OpenAIMessage],
    Option<serde_json::Value>,
) {
    if target_format != openproxy_types::TargetFormat::Anthropic
        || adapter_id != "claude-code"
        // The registry tracks the original client history. A target-specific
        // prefix must not be hidden in a reusable server-side thread.
        || ctx.req.active_system_prefix.is_some()
        || ctx.req.openai_request.extra.contains_key("thread")
    {
        return (messages_ref, None);
    }

    let Some(api_key_id) = ctx.req.api_key_id else {
        return (messages_ref, None);
    };
    let account_id = ctx
        .current_target
        .as_ref()
        .and_then(|rt| rt.target.account_id);

    let canonical_session = crate::stages::target_headers::session::resolve_canonical_session(
        &ctx.req.request_headers,
        &ctx.req.openai_request,
    );
    let key = MessageThreadKey::new(api_key_id, account_id, canonical_session);

    if !ctx
        .pipeline
        .message_threads
        .should_opt_in_synthetic_threads(&key)
    {
        return (messages_ref, None);
    }

    if let Some((prev_msg_id, slice_from)) = ctx
        .pipeline
        .message_threads
        .plan_continuation(&key, messages_ref)
    {
        if slice_from < messages_ref.len() {
            let thread = serde_json::json!({
                "type": "continue",
                "previous_message_id": prev_msg_id,
            });
            return (&messages_ref[slice_from..], Some(thread));
        }
    } else {
        let thread = serde_json::json!({
            "type": "create"
        });
        return (messages_ref, Some(thread));
    }

    (messages_ref, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user_msg(text: &str) -> OpenAIMessage {
        OpenAIMessage {
            role: "user".to_string(),
            content: Some(serde_json::Value::String(text.to_string())),
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extra: Default::default(),
        }
    }

    fn assistant_msg(text: &str) -> OpenAIMessage {
        OpenAIMessage {
            role: "assistant".to_string(),
            content: Some(serde_json::Value::String(text.to_string())),
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extra: Default::default(),
        }
    }

    #[test]
    fn test_message_thread_registry_plan_and_record() {
        let registry = MessageThreadRegistry::new();
        let key = MessageThreadKey::new(ApiKeyId(1), Some(AccountId(10)), "sess-test-123");

        let msg1 = user_msg("hello 1");
        let initial_msgs = vec![msg1.clone()];
        assert!(registry.plan_continuation(&key, &initial_msgs).is_none());

        let reply = assistant_msg("hi there");
        let turn1_history = vec![msg1.clone(), reply.clone()];
        registry.record_success(key.clone(), None, &turn1_history, "msg_01abc");

        let msg2 = user_msg("what is my name?");
        let turn2_msgs = vec![msg1, reply.clone(), msg2.clone()];
        let plan = registry.plan_continuation(&key, &turn2_msgs);
        assert!(plan.is_some());
        let (prev_id, slice_from) = plan.expect("continuation plan");
        assert_eq!(prev_id, "msg_01abc");
        assert_eq!(slice_from, 2);

        // If history diverges, plan returns None.
        let diverged_msgs = vec![user_msg("different hello"), reply, msg2];
        assert!(registry.plan_continuation(&key, &diverged_msgs).is_none());
    }

    #[test]
    fn test_message_thread_registry_isolates_tenants_and_accounts() {
        let registry = MessageThreadRegistry::new();
        let tenant_a = MessageThreadKey::new(ApiKeyId(10), Some(AccountId(1)), "shared-sess");
        let tenant_b = MessageThreadKey::new(ApiKeyId(20), Some(AccountId(1)), "shared-sess");
        let tenant_a_other_account =
            MessageThreadKey::new(ApiKeyId(10), Some(AccountId(2)), "shared-sess");

        let turn1 = vec![user_msg("hi")];
        let turn2 = vec![user_msg("hi"), user_msg("repeat our conversation")];

        registry.record_success(tenant_a.clone(), None, &turn1, "msg_tenant_a");

        // Tenant B with identical session id and prefix must never continue Tenant A's thread.
        assert_eq!(registry.plan_continuation(&tenant_b, &turn2), None);
        // Same tenant routed to a different upstream account must not reuse the previous account's thread.
        assert_eq!(
            registry.plan_continuation(&tenant_a_other_account, &turn2),
            None
        );

        // Tenant B invalidating or marking stateless must not affect Tenant A's thread.
        registry.invalidate(&tenant_b);
        registry.mark_stateless(&tenant_b);
        assert!(registry.should_opt_in_synthetic_threads(&tenant_a));
        assert_eq!(
            registry.plan_continuation(&tenant_a, &turn2),
            Some(("msg_tenant_a".to_string(), 1))
        );
    }

    #[test]
    fn test_message_thread_registry_enforces_capacity_bound() {
        let registry = MessageThreadRegistry::with_max_entries(8);
        let turn1 = vec![user_msg("hello")];
        let turn2 = vec![user_msg("hello"), user_msg("next")];

        for i in 0..32u64 {
            let key = MessageThreadKey::new(ApiKeyId(1), Some(AccountId(1)), format!("sess-{i}"));
            registry.record_success(key, None, &turn1, &format!("msg-{i}"));
            assert!(
                registry.len() <= 8,
                "registry exceeded capacity bound: {}",
                registry.len()
            );
        }

        let oldest = MessageThreadKey::new(ApiKeyId(1), Some(AccountId(1)), "sess-0");
        assert_eq!(registry.plan_continuation(&oldest, &turn2), None);

        let newest = MessageThreadKey::new(ApiKeyId(1), Some(AccountId(1)), "sess-31");
        assert_eq!(
            registry.plan_continuation(&newest, &turn2),
            Some(("msg-31".to_string(), 1))
        );
    }
}
