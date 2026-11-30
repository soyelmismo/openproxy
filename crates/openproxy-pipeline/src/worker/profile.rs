//! Opt-in group commit and journal worker telemetry.
//!
//! Enabled strictly under `feature = "benchmark-profile"`. All timers, locks,
//! and module structures disappear in default builds.
//! Measures bounded log2 histograms (sizes, microsecond wait and transaction times)
//! without recording sensitive payloads, job contents, or IDs.

use serde::Serialize;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

static ACTIVE: AtomicBool = AtomicBool::new(false);
static ADMISSION_METRICS: Mutex<StageMetrics> = Mutex::new(StageMetrics::new());
static REPLAY_METRICS: Mutex<StageMetrics> = Mutex::new(StageMetrics::new());

/// Bounded log2 histogram for non-negative values (counts or microseconds).
pub use openproxy_types::Log2Histogram as Histogram;

#[derive(Debug, Clone, Default, Serialize)]
pub struct StageMetrics {
    pub batches: u64,
    pub entries: u64,
    pub batch_size: Histogram,
    /// Oldest admission's enqueue-to-dequeue wait per batch, excluding the
    /// separately reported SQLite lock wait and transaction duration.
    /// Replay does not enqueue here and leaves this histogram empty.
    pub queue_wait_us: Histogram,
    pub lock_wait_us: Histogram,
    pub transaction_us: Histogram,
}

impl StageMetrics {
    pub const fn new() -> Self {
        Self {
            batches: 0,
            entries: 0,
            batch_size: Histogram::new(),
            queue_wait_us: Histogram::new(),
            lock_wait_us: Histogram::new(),
            transaction_us: Histogram::new(),
        }
    }

    pub fn clear(&mut self) {
        *self = Self::new();
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Snapshot {
    pub admission: StageMetrics,
    pub replay: StageMetrics,
}

/// Starts collecting group-commit and drain metrics.
pub fn start() {
    ADMISSION_METRICS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear();
    REPLAY_METRICS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear();
    ACTIVE.store(true, Ordering::Relaxed);
}

/// Stops collecting metrics and returns a serialized snapshot.
pub fn stop() -> Snapshot {
    ACTIVE.store(false, Ordering::Relaxed);
    let admission = ADMISSION_METRICS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let replay = REPLAY_METRICS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    Snapshot { admission, replay }
}

#[inline]
pub fn is_active() -> bool {
    ACTIVE.load(Ordering::Relaxed)
}

#[inline]
pub(crate) fn record_admission_commit(
    batch_size: usize,
    queue_wait: Duration,
    lock_wait: Duration,
    transaction: Duration,
) {
    if !is_active() {
        return;
    }
    let mut g = ADMISSION_METRICS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !is_active() {
        return;
    }
    g.batches = g.batches.saturating_add(1);
    g.entries = g.entries.saturating_add(batch_size as u64);
    g.batch_size.record(batch_size as u64);
    g.queue_wait_us
        .record(queue_wait.as_micros().min(u64::MAX as u128) as u64);
    g.lock_wait_us
        .record(lock_wait.as_micros().min(u64::MAX as u128) as u64);
    g.transaction_us
        .record(transaction.as_micros().min(u64::MAX as u128) as u64);
}

#[inline]
pub(crate) fn record_replay_commit(batch_size: usize, lock_wait: Duration, transaction: Duration) {
    if !is_active() {
        return;
    }
    let mut g = REPLAY_METRICS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !is_active() {
        return;
    }
    g.batches = g.batches.saturating_add(1);
    g.entries = g.entries.saturating_add(batch_size as u64);
    g.batch_size.record(batch_size as u64);
    g.lock_wait_us
        .record(lock_wait.as_micros().min(u64::MAX as u128) as u64);
    g.transaction_us
        .record(transaction.as_micros().min(u64::MAX as u128) as u64);
}

#[cfg(test)]
#[path = "../../tests/unit/worker__profile.rs"]
mod tests;
