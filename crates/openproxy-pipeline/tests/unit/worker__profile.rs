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
