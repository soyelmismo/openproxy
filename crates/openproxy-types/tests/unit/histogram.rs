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

    h.record(u64::MAX);
    assert_eq!(h.percentile_upper_bound(1.0), u64::MAX);

    h.reset();
    assert_eq!(h, Log2Histogram::new());
}
