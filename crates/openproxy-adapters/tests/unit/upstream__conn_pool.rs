use super::*;

#[test]
fn test_pool_entry_creation() {
    let entry = PoolEntry::new();
    assert_eq!(entry.reuses.load(Ordering::SeqCst), 0);
    assert_eq!(entry.total.load(Ordering::SeqCst), 0);
}

#[test]
fn test_pool_record_dial() {
    let pool = UpstreamConnectionPool::new();
    let key = HostKey::new(Scheme::Https, "example.com", 443);
    pool.record_dial(key.clone());

    assert_eq!(pool.total(), 1);
    assert_eq!(pool.reuses(), 0);
    assert_eq!(pool.host_count(), 1);
    assert_eq!(pool.reuses_for(&key), 0);
}

#[test]
fn test_pool_record_reuse() {
    let pool = UpstreamConnectionPool::new();
    let key = HostKey::new(Scheme::Https, "example.com", 443);
    pool.record_dial(key.clone());
    pool.record_reuse(key.clone());

    assert_eq!(pool.total(), 2);
    assert_eq!(pool.reuses(), 1);
    assert_eq!(pool.host_count(), 1);
    assert_eq!(pool.reuses_for(&key), 1);
}

#[test]
fn test_pool_eviction() {
    let pool = UpstreamConnectionPool::new();
    let key1 = HostKey::new(Scheme::Https, "example.com", 443);
    let key2 = HostKey::new(Scheme::Http, "test.com", 80);

    pool.record_dial(key1);
    pool.record_dial(key2);

    assert_eq!(pool.host_count(), 2);

    let evicted = pool.evict_older_than(Duration::from_hours(1));
    assert_eq!(evicted, 0);
    assert_eq!(pool.host_count(), 2);

    std::thread::sleep(Duration::from_millis(5));

    let evicted = pool.evict_older_than(Duration::from_millis(0));
    assert_eq!(evicted, 2);
    assert_eq!(pool.host_count(), 0);
}

#[test]
fn test_pool_proxy_isolation() {
    let pool = UpstreamConnectionPool::new();
    let key_direct = HostKey::new(Scheme::Https, "api.openai.com", 443);
    let key_p1 = HostKey::with_proxy(
        Scheme::Https,
        "api.openai.com",
        443,
        Some("http://proxy1.local:8080".into()),
    );
    let key_p2 = HostKey::with_proxy(
        Scheme::Https,
        "api.openai.com",
        443,
        Some("http://proxy2.local:8080".into()),
    );

    assert_ne!(key_direct, key_p1);
    assert_ne!(key_p1, key_p2);
    assert_ne!(key_direct, key_p2);

    pool.record_dial(key_direct.clone());
    pool.record_dial(key_p1.clone());
    pool.record_dial(key_p2.clone());

    assert_eq!(pool.host_count(), 3);
    assert!(pool.contains_host(&key_direct));
    assert!(pool.contains_host(&key_p1));
    assert!(pool.contains_host(&key_p2));

    pool.record_reuse(key_p1.clone());
    assert_eq!(pool.reuses_for(&key_direct), 0);
    assert_eq!(pool.reuses_for(&key_p1), 1);
    assert_eq!(pool.reuses_for(&key_p2), 0);
}
