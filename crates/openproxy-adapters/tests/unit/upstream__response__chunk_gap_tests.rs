use super::{ChunkGapTracker, Instant};
use std::time::Duration;

/// Synthetic timeline: offsets are relative, so `Instant` arithmetic
/// stays valid regardless of the platform's monotonic origin.
fn at(ms: u64) -> Instant {
    Instant::now() + Duration::from_millis(ms)
}

#[test]
fn no_telemetry_before_two_notes() {
    let mut t = ChunkGapTracker::default();
    assert_eq!(t.max_gap_ms(), None);
    assert_eq!(t.avg_gap_ms(), None);
    t.note(at(0));
    // Single-chunk stream: still no measurable gap.
    assert_eq!(t.max_gap_ms(), None);
    assert_eq!(t.avg_gap_ms(), None);
}

#[test]
fn tracks_max_and_mean_of_survived_gaps() {
    let mut t = ChunkGapTracker::default();
    t.note(at(0));
    t.note(at(8_000));
    t.note(at(9_000));
    assert_eq!(t.max_gap_ms(), Some(8_000));
    assert_eq!(t.avg_gap_ms(), Some(4_500));
}

#[test]
fn later_longer_gap_becomes_the_max() {
    let mut t = ChunkGapTracker::default();
    t.note(at(0));
    t.note(at(2_000));
    t.note(at(12_000));
    assert_eq!(t.max_gap_ms(), Some(10_000));
    assert_eq!(t.avg_gap_ms(), Some(6_000));
}

#[test]
fn out_of_order_notes_collapse_to_zero() {
    // saturating_duration_since never underflows; a backwards instant
    // records a 0ms gap instead of panicking.
    let mut t = ChunkGapTracker::default();
    t.note(at(5_000));
    t.note(at(1_000));
    assert_eq!(t.max_gap_ms(), Some(0));
}
