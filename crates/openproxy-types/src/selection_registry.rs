use crate::ids::ComboTargetId;
use crate::time::now_ms;
use std::collections::HashMap;
use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Default)]
pub struct SelectionRegistry {
    inner: RwLock<HashMap<i64, SelectionRegistryEntry>>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TargetReputationMetrics {
    pub success_count: u64,
    pub failure_count: u64,
    pub timeout_count: u64,
    pub latency_samples: u64,
    pub total_latency_ms: u64,
    pub last_success_ms: u64,
    pub last_activity_ms: u64,
}

#[derive(Debug, Default)]
struct SelectionRegistryEntry {
    last_success_ms: AtomicU64,
    last_activity_ms: AtomicU64,
    request_count: AtomicU64,
    success_count: AtomicU64,
    failure_count: AtomicU64,
    timeout_count: AtomicU64,
    total_latency_ms: AtomicU64,
    latency_samples: AtomicU64,
}

impl SelectionRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    fn update_entry(&self, target_id: ComboTargetId, update: impl FnOnce(&SelectionRegistryEntry)) {
        {
            let g = self.inner.read().unwrap_or_else(|e| e.into_inner());
            if let Some(e) = g.get(&target_id.0) {
                update(e);
                return;
            }
        }

        let mut g = self.inner.write().unwrap_or_else(|e| e.into_inner());
        let e = g.entry(target_id.0).or_default();
        update(e);
    }

    pub fn record_success(&self, target_id: ComboTargetId) {
        self.record_success_with_latency(target_id, 0);
    }

    pub fn record_success_with_latency(&self, target_id: ComboTargetId, latency_ms: u64) {
        let now = now_ms();
        self.update_entry(target_id, |e| {
            e.last_success_ms.store(now, Ordering::Relaxed);
            e.last_activity_ms.store(now, Ordering::Relaxed);
            e.request_count.fetch_add(1, Ordering::Relaxed);
            e.success_count.fetch_add(1, Ordering::Relaxed);
            if latency_ms > 0 {
                e.total_latency_ms.fetch_add(latency_ms, Ordering::Relaxed);
                e.latency_samples.fetch_add(1, Ordering::Relaxed);
            }
        });
    }

    pub fn record_failure(&self, target_id: ComboTargetId) {
        self.record_failure_with_kind(target_id, false);
    }

    pub fn record_failure_with_kind(&self, target_id: ComboTargetId, is_timeout: bool) {
        let now = now_ms();
        self.update_entry(target_id, |e| {
            e.last_activity_ms.store(now, Ordering::Relaxed);
            e.last_success_ms.store(0, Ordering::Relaxed);
            e.request_count.fetch_add(1, Ordering::Relaxed);
            e.failure_count.fetch_add(1, Ordering::Relaxed);
            if is_timeout {
                e.timeout_count.fetch_add(1, Ordering::Relaxed);
            }
        });
    }

    /// Composite reputation score in [0.05, 1.0]: successes / (successes +
    /// failures), damped by a timeout penalty, a 0.6x penalty for a failure in the
    /// last 60s, and latency above 10s. A target with no traffic in the window
    /// scores 1.0.
    pub fn reputation_score(&self, target_id: ComboTargetId, window_secs: u64) -> f64 {
        let g = self.inner.read().unwrap_or_else(|e| e.into_inner());
        let Some(e) = g.get(&target_id.0) else {
            return 1.0;
        };

        let last_activity = e.last_activity_ms.load(Ordering::Relaxed);
        if last_activity == 0 {
            return 1.0;
        }

        let now = now_ms();
        let window_ms = window_secs.saturating_mul(1000);
        if now.saturating_sub(last_activity) > window_ms {
            return 1.0;
        }

        let successes = e.success_count.load(Ordering::Relaxed);
        let failures = e.failure_count.load(Ordering::Relaxed);
        let timeouts = e.timeout_count.load(Ordering::Relaxed);
        let total = successes.saturating_add(failures);
        if total == 0 {
            return 1.0;
        }

        let success_rate = (successes as f64) / (total as f64);

        let timeout_factor = if timeouts > 0 {
            let timeout_ratio = (timeouts as f64) / (total as f64);
            (1.0 - (0.5 * timeout_ratio)).clamp(0.2, 1.0)
        } else {
            1.0
        };

        let last_success = e.last_success_ms.load(Ordering::Relaxed);
        let recency_penalty =
            if last_success < last_activity && now.saturating_sub(last_activity) < 60_000 {
                0.6
            } else {
                1.0
            };

        let latency_samples = e.latency_samples.load(Ordering::Relaxed);
        let latency_factor = if let Some(avg_ms) = e
            .total_latency_ms
            .load(Ordering::Relaxed)
            .checked_div(latency_samples)
        {
            if avg_ms > 10_000 {
                let excess = (avg_ms - 10_000) as f64;
                (1.0 - (excess / 50_000.0)).clamp(0.2, 1.0)
            } else {
                1.0
            }
        } else {
            1.0
        };

        (success_rate * timeout_factor * recency_penalty * latency_factor).clamp(0.05, 1.0)
    }

    pub fn target_metrics(&self, target_id: ComboTargetId) -> TargetReputationMetrics {
        let g = self.inner.read().unwrap_or_else(|e| e.into_inner());
        if let Some(e) = g.get(&target_id.0) {
            TargetReputationMetrics {
                success_count: e.success_count.load(Ordering::Relaxed),
                failure_count: e.failure_count.load(Ordering::Relaxed),
                timeout_count: e.timeout_count.load(Ordering::Relaxed),
                latency_samples: e.latency_samples.load(Ordering::Relaxed),
                total_latency_ms: e.total_latency_ms.load(Ordering::Relaxed),
                last_success_ms: e.last_success_ms.load(Ordering::Relaxed),
                last_activity_ms: e.last_activity_ms.load(Ordering::Relaxed),
            }
        } else {
            TargetReputationMetrics::default()
        }
    }

    pub fn record_request(&self, target_id: ComboTargetId) {
        let now = now_ms();
        self.update_entry(target_id, |e| {
            e.last_activity_ms.store(now, Ordering::Relaxed);
            let _ = e
                .request_count
                .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
                    Some(v.saturating_add(1))
                });
        });
    }

    pub fn last_success_within(&self, target_id: ComboTargetId, window_secs: u64) -> u64 {
        let g = self.inner.read().unwrap_or_else(|e| e.into_inner());
        if let Some(e) = g.get(&target_id.0) {
            let success_ms = e.last_success_ms.load(Ordering::Relaxed);
            if success_ms > 0 {
                let now = now_ms();
                let window_ms = window_secs.saturating_mul(1000);
                if now.saturating_sub(success_ms) <= window_ms {
                    return success_ms;
                }
            }
        }
        0
    }

    pub fn last_activity_within(&self, target_id: ComboTargetId, window_secs: u64) -> u64 {
        let g = self.inner.read().unwrap_or_else(|e| e.into_inner());
        if let Some(e) = g.get(&target_id.0) {
            let activity_ms = e.last_activity_ms.load(Ordering::Relaxed);
            if activity_ms > 0 {
                let now = now_ms();
                let window_ms = window_secs.saturating_mul(1000);
                if now.saturating_sub(activity_ms) <= window_ms {
                    return activity_ms;
                }
            }
        }
        0
    }

    fn resolve_entry_reference_ms(e: &SelectionRegistryEntry) -> u64 {
        let success_ms = e.last_success_ms.load(Ordering::Relaxed);
        if success_ms > 0 {
            success_ms
        } else {
            e.last_activity_ms.load(Ordering::Relaxed)
        }
    }

    fn get_entry_request_count(e: &SelectionRegistryEntry, window_secs: u64) -> u64 {
        let request_count = e.request_count.load(Ordering::Relaxed);
        if request_count == 0 {
            return 0;
        }
        let reference_ms = Self::resolve_entry_reference_ms(e);
        if reference_ms == 0 {
            return request_count;
        }
        let window_ms = window_secs.saturating_mul(1000);
        if now_ms().saturating_sub(reference_ms) <= window_ms {
            request_count
        } else {
            0
        }
    }

    pub fn request_count_within(&self, target_id: ComboTargetId, window_secs: u64) -> u64 {
        let g = self.inner.read().unwrap_or_else(|e| e.into_inner());
        g.get(&target_id.0)
            .map_or(0, |e| Self::get_entry_request_count(e, window_secs))
    }

    pub fn prune_stale(&self, max_age: std::time::Duration) -> usize {
        let mut g = self.inner.write().unwrap_or_else(|e| e.into_inner());
        let now = now_ms();
        let cutoff = now.saturating_sub(max_age.as_millis() as u64);
        let before = g.len();
        g.retain(|_, e| {
            let last_active = e
                .last_success_ms
                .load(Ordering::Relaxed)
                .max(e.last_activity_ms.load(Ordering::Relaxed));
            last_active > 0 && last_active >= cutoff
        });
        before - g.len()
    }

    pub fn len(&self) -> usize {
        self.inner.read().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn is_empty(&self) -> bool {
        self.inner
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    }
}

#[cfg(test)]
#[path = "../tests/unit/selection_registry.rs"]
mod tests;
