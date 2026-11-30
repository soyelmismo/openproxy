//! Bounded power-of-two (log2) histogram for non-negative integer metrics
//! (durations in ns/us, batch sizes, etc.).

use serde::{Deserialize, Serialize};

/// Number of log2 buckets (indices `0..=31`, covering `0..2^32` with overflow in bucket 31).
pub const NUM_LOG2_BUCKETS: usize = 32;

/// Bounded log2 histogram storing exact count, sum, min/max, and 32 power-of-two buckets.
///
/// Bucket `0` covers `[0, 1]`, bucket `i` (`1..=30`) covers `[2^i, 2^(i+1) - 1]`,
/// and bucket `31` absorbs values `>= 2^31` (falling back to `max` for upper bounds).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Log2Histogram {
    pub count: u64,
    pub sum: u64,
    pub min: Option<u64>,
    pub max: Option<u64>,
    pub buckets: [u64; NUM_LOG2_BUCKETS],
}

impl Default for Log2Histogram {
    fn default() -> Self {
        Self::new()
    }
}

impl Log2Histogram {
    /// Creates an empty histogram (const-constructible for static metrics).
    pub const fn new() -> Self {
        Self {
            count: 0,
            sum: 0,
            min: None,
            max: None,
            buckets: [0; NUM_LOG2_BUCKETS],
        }
    }

    /// Returns the bucket index in `0..NUM_LOG2_BUCKETS` for `value`.
    #[inline]
    pub const fn bucket_index(value: u64) -> usize {
        if value == 0 {
            0
        } else {
            let log = value.ilog2() as usize;
            if log >= NUM_LOG2_BUCKETS {
                NUM_LOG2_BUCKETS - 1
            } else {
                log
            }
        }
    }

    /// Records a single non-negative sample using saturating arithmetic.
    pub fn record(&mut self, value: u64) {
        self.count = self.count.saturating_add(1);
        self.sum = self.sum.saturating_add(value);
        self.min = Some(self.min.map_or(value, |m| m.min(value)));
        self.max = Some(self.max.map_or(value, |m| m.max(value)));
        let idx = Self::bucket_index(value);
        self.buckets[idx] = self.buckets[idx].saturating_add(1);
    }

    /// Total number of recorded samples.
    #[inline]
    pub const fn count(&self) -> u64 {
        self.count
    }

    /// Saturated sum of all recorded samples.
    #[inline]
    pub const fn sum(&self) -> u64 {
        self.sum
    }

    /// Minimum recorded sample, or `None` if empty.
    #[inline]
    pub const fn min(&self) -> Option<u64> {
        self.min
    }

    /// Maximum recorded sample, or `None` if empty.
    #[inline]
    pub const fn max(&self) -> Option<u64> {
        self.max
    }

    /// Raw bucket counts.
    #[inline]
    pub const fn buckets(&self) -> &[u64; NUM_LOG2_BUCKETS] {
        &self.buckets
    }

    /// Upper-bound estimate for percentile `p` (e.g. `0.95` for p95, `0.99` for p99).
    /// Returns `0` when the histogram is empty.
    pub fn percentile_upper_bound(&self, p: f64) -> u64 {
        if self.count == 0 || p.is_nan() {
            return 0;
        }
        if p.is_infinite() && p.is_sign_positive() {
            return self.max.unwrap_or(0);
        }
        let p = p.clamp(0.0, 1.0);
        let target_rank = ((self.count as f64) * p).ceil().max(1.0) as u64;
        let mut accumulated = 0u64;
        for (i, &bucket_count) in self.buckets.iter().enumerate() {
            accumulated = accumulated.saturating_add(bucket_count);
            if accumulated >= target_rank {
                if i == NUM_LOG2_BUCKETS - 1 {
                    return self.max.unwrap_or(0);
                }
                return (1u64 << (i + 1)).saturating_sub(1);
            }
        }
        self.max.unwrap_or(0)
    }

    /// Alias for [`Self::percentile_upper_bound`].
    #[inline]
    pub fn quantile_upper_bound(&self, p: f64) -> u64 {
        self.percentile_upper_bound(p)
    }

    /// Resets all counters and buckets to zero.
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Alias for [`Self::reset`].
    #[inline]
    pub fn clear(&mut self) {
        self.reset();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bucket_index_edges_and_saturation() {
        assert_eq!(Log2Histogram::bucket_index(0), 0);
        assert_eq!(Log2Histogram::bucket_index(1), 0);
        assert_eq!(Log2Histogram::bucket_index(2), 1);
        assert_eq!(Log2Histogram::bucket_index(3), 1);
        assert_eq!(Log2Histogram::bucket_index(4), 2);
        assert_eq!(Log2Histogram::bucket_index(u64::MAX), NUM_LOG2_BUCKETS - 1);
    }

    #[test]
    fn record_percentiles_and_reset() {
        let mut h = Log2Histogram::new();
        assert_eq!(h.count(), 0);
        assert_eq!(h.percentile_upper_bound(0.95), 0);

        h.record(100);
        h.record(200);
        h.record(500);
        assert_eq!(h.count(), 3);
        assert_eq!(h.sum(), 800);
        assert_eq!(h.min(), Some(100));
        assert_eq!(h.max(), Some(500));
        assert!(h.percentile_upper_bound(0.95) >= 500);
        assert_eq!(h.quantile_upper_bound(0.95), h.percentile_upper_bound(0.95));

        h.record(u64::MAX);
        assert_eq!(h.percentile_upper_bound(1.0), u64::MAX);

        h.reset();
        assert_eq!(h, Log2Histogram::new());
    }
}
