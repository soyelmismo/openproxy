use openproxy_types::combos::ComboTarget;
use openproxy_types::config::CircuitBreakerConfig;
use openproxy_types::ids::{AccountId, ModelRowId};
use parking_lot::RwLock;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CircuitBreakerKey {
    Account(AccountId),
    Model(AccountId, ModelRowId),
}

impl CircuitBreakerKey {
    pub fn from_target(
        aid: AccountId,
        scope: openproxy_types::providers::RateLimitScope,
        model_row_id: Option<ModelRowId>,
    ) -> Self {
        if scope == openproxy_types::providers::RateLimitScope::Model {
            CircuitBreakerKey::Model(aid, model_row_id.unwrap_or(ModelRowId(0)))
        } else {
            CircuitBreakerKey::Account(aid)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Health {
    Healthy,
    Degraded,
    Unhealthy,
}

#[derive(Debug)]
struct AccountBreaker {
    unhealthy_until: Option<Instant>,
    last_activity_ms: AtomicU64,
    consecutive_failures: u8,
    state: Health,
}

use openproxy_types::now_ms;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FailureOutcome {
    pub health: Health,
    pub just_opened: bool,
    pub consecutive_failures: u8,
    pub threshold: u8,
}

#[derive(Clone)]
pub struct CircuitBreakerRegistry {
    inner: Arc<RwLock<HashMap<CircuitBreakerKey, AccountBreaker>>>,
    threshold: u8,
    unhealthy_duration: Duration,
}

impl CircuitBreakerRegistry {
    pub fn new(config: &CircuitBreakerConfig) -> Self {
        Self {
            inner: Arc::new(RwLock::new(HashMap::new())),
            threshold: config.failure_threshold,
            unhealthy_duration: Duration::from_millis(config.unhealthy_duration_ms),
        }
    }

    pub fn is_healthy(&self, account: CircuitBreakerKey) -> Health {
        let read_guard = self.inner.read();
        let Some(entry) = read_guard.get(&account) else {
            return Health::Healthy;
        };

        if entry.state == Health::Healthy {
            entry.last_activity_ms.store(now_ms(), Ordering::Relaxed);
            return Health::Healthy;
        }

        let now = Instant::now();
        let is_expired = entry.state == Health::Unhealthy
            && entry.unhealthy_until.is_some_and(|until| now >= until);

        if !is_expired {
            entry.last_activity_ms.store(now_ms(), Ordering::Relaxed);
            return entry.state;
        }

        drop(read_guard);
        let mut g = self.inner.write();
        if let Some(entry) = g.get_mut(&account) {
            if entry.state == Health::Unhealthy
                && let Some(until) = entry.unhealthy_until
                && Instant::now() >= until
            {
                entry.state = Health::Healthy;
                entry.consecutive_failures = 0;
                entry.unhealthy_until = None;
            }
            entry.last_activity_ms.store(now_ms(), Ordering::Relaxed);
            entry.state
        } else {
            Health::Healthy
        }
    }

    pub fn is_target_healthy(&self, target: &ComboTarget) -> bool {
        match target.account_id {
            Some(aid) => {
                let key = CircuitBreakerKey::from_target(
                    aid,
                    target.rate_limit_scope,
                    target.model_row_id,
                );
                self.is_healthy(key) == Health::Healthy
            }
            None => true,
        }
    }

    pub fn record_success(&self, account: CircuitBreakerKey) {
        let mut g = self.inner.write();
        if let Some(entry) = g.get_mut(&account) {
            entry.consecutive_failures = 0;
            entry.state = Health::Healthy;
            entry.unhealthy_until = None;
            entry.last_activity_ms.store(now_ms(), Ordering::Relaxed);
        }
    }

    pub fn record_failure(&self, account: CircuitBreakerKey) -> Health {
        self.record_failure_outcome(account).health
    }

    pub fn record_failure_outcome(&self, account: CircuitBreakerKey) -> FailureOutcome {
        let mut g = self.inner.write();
        let entry = g.entry(account).or_insert_with(|| AccountBreaker {
            consecutive_failures: 0,
            state: Health::Healthy,
            unhealthy_until: None,
            last_activity_ms: AtomicU64::new(now_ms()),
        });
        entry.consecutive_failures = entry.consecutive_failures.saturating_add(1);
        let just_opened =
            if entry.consecutive_failures >= self.threshold && entry.state != Health::Unhealthy {
                entry.state = Health::Unhealthy;
                entry.unhealthy_until = Some(Instant::now() + self.unhealthy_duration);
                true
            } else {
                false
            };
        entry.last_activity_ms.store(now_ms(), Ordering::Relaxed);
        FailureOutcome {
            health: entry.state,
            just_opened,
            consecutive_failures: entry.consecutive_failures,
            threshold: self.threshold,
        }
    }

    /// Forces the account circuit open for terminal account faults (402/401).
    /// Production path calls this from `stages::target`; tests reuse it to
    /// seed the same state deterministically.
    pub fn force_unhealthy(&self, account: CircuitBreakerKey) {
        let mut g = self.inner.write();
        g.insert(
            account,
            AccountBreaker {
                consecutive_failures: self.threshold,
                state: Health::Unhealthy,
                unhealthy_until: Some(Instant::now() + self.unhealthy_duration),
                last_activity_ms: AtomicU64::new(now_ms()),
            },
        );
    }

    pub fn prune_idle(&self, max_idle: Duration) -> usize {
        let mut g = self.inner.write();
        let cutoff = now_ms().saturating_sub(max_idle.as_millis() as u64);
        let now = Instant::now();
        let mut pruned = 0;
        g.retain(|_, e| {
            let is_actively_unhealthy =
                e.state == Health::Unhealthy && e.unhealthy_until.is_some_and(|until| now < until);
            let keep =
                is_actively_unhealthy || e.last_activity_ms.load(Ordering::Relaxed) >= cutoff;
            if !keep {
                pruned += 1;
            }
            keep
        });
        if g.capacity() > g.len().saturating_mul(4) {
            g.shrink_to_fit();
        }
        pruned
    }

    pub fn len(&self) -> usize {
        self.inner.read().len()
    }

    pub fn is_empty(&self) -> bool {
        self.inner.read().is_empty()
    }
}

#[cfg(test)]
#[path = "../tests/unit/circuit_breaker.rs"]
mod tests;
