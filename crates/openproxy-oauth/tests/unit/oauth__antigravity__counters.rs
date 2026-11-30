use super::*;

#[test]
fn test_invalid_grant_counters_capacity_bounding() {
    let map = DashMap::new();
    for i in 0..MAX_INVALID_GRANT_ENTRIES {
        bump_in_map(&map, AccountId(i as i64));
    }
    assert_eq!(map.len(), MAX_INVALID_GRANT_ENTRIES);

    bump_in_map(&map, AccountId(0));
    bump_in_map(&map, AccountId(0)); // count == 3 (threshold)

    // a new entry triggers pruning of the saturated ones
    bump_in_map(&map, AccountId((MAX_INVALID_GRANT_ENTRIES + 1) as i64));
    assert!(map.len() <= MAX_INVALID_GRANT_ENTRIES);
}

#[test]
fn test_invalid_grant_counters_saturation_600_accounts() {
    let map = DashMap::new();
    // 600 distinct accounts, each below threshold
    for i in 0..600 {
        bump_in_map(&map, AccountId(i));
        assert!(
            map.len() <= MAX_INVALID_GRANT_ENTRIES,
            "Capacity exceeded at index {}: len is {}",
            i,
            map.len()
        );
    }
    assert_eq!(map.len(), MAX_INVALID_GRANT_ENTRIES);
}

#[test]
fn test_invalid_grant_counters_eviction_order_threshold_first() {
    let map = DashMap::new();
    for i in 0..MAX_INVALID_GRANT_ENTRIES {
        bump_in_map(&map, AccountId(i as i64));
    }
    assert_eq!(map.len(), MAX_INVALID_GRANT_ENTRIES);

    // account 10 saturates to threshold
    bump_in_map(&map, AccountId(10));
    bump_in_map(&map, AccountId(10));
    assert_eq!(
        map.get(&10).unwrap().load(Ordering::Relaxed),
        ANTIGRAVITY_INVALID_GRANT_THRESHOLD
    );

    assert_eq!(map.get(&20).unwrap().load(Ordering::Relaxed), 1);

    // a new account evicts the saturated one before an active one
    bump_in_map(&map, AccountId(9999));
    assert!(map.len() <= MAX_INVALID_GRANT_ENTRIES);
    assert!(
        !map.contains_key(&10),
        "Saturated account 10 should have been evicted first"
    );
    assert!(
        map.contains_key(&20),
        "Active account 20 should be retained"
    );
    assert!(
        map.contains_key(&9999),
        "New account 9999 should be inserted"
    );
}
