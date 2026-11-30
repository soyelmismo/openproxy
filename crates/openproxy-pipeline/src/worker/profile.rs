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
mod tests {
    use super::*;

    #[test]
    fn test_histogram_recording_and_quantile() {
        let mut h = Histogram::new();
        assert_eq!(h.percentile_upper_bound(0.95), 0);
        h.record(10);
        h.record(20);
        h.record(100);
        assert_eq!(h.count, 3);
        assert_eq!(h.sum, 130);
        assert_eq!(h.min, Some(10));
        assert_eq!(h.max, Some(100));
        assert!(h.percentile_upper_bound(0.95) >= 100);
        h.record(u64::MAX);
        assert_eq!(h.percentile_upper_bound(1.0), u64::MAX);
    }

    #[test]
    fn test_profile_lifecycle() {
        start();
        assert!(is_active());
        record_admission_commit(
            5,
            Duration::from_micros(10),
            Duration::from_micros(20),
            Duration::from_micros(30),
        );
        record_replay_commit(12, Duration::from_micros(15), Duration::from_micros(25));
        let snap = stop();
        assert!(!is_active());
        assert_eq!(snap.admission.batches, 1);
        assert_eq!(snap.admission.entries, 5);
        assert_eq!(snap.admission.batch_size.count, 1);
        assert_eq!(snap.replay.batches, 1);
        assert_eq!(snap.replay.entries, 12);
        assert_eq!(snap.replay.batch_size.count, 1);
    }
}
