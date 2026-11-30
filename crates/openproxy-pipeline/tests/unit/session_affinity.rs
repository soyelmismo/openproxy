use super::*;

#[test]
fn test_session_affinity_lifecycle() {
    let registry = SessionAffinityRegistry::new();
    let key = SessionAffinityKey {
        api_key_id: Some(ApiKeyId(1)),
        session_hash: 12345,
        combo_id: ComboId(505),
    };
    let target = ComboTargetId(5368);

    assert_eq!(registry.get(key), None);

    registry.set(key, target);
    assert_eq!(registry.get(key), Some(target));

    registry.invalidate(&key);
    assert_eq!(registry.get(key), None);
}

#[test]
fn test_session_affinity_isolates_tenants() {
    let registry = SessionAffinityRegistry::new();
    let tenant_a = SessionAffinityKey {
        api_key_id: Some(ApiKeyId(10)),
        session_hash: 42,
        combo_id: ComboId(505),
    };
    let tenant_b = SessionAffinityKey {
        api_key_id: Some(ApiKeyId(20)),
        session_hash: 42,
        combo_id: ComboId(505),
    };

    registry.set(tenant_a, ComboTargetId(100));
    registry.set(tenant_b, ComboTargetId(200));

    assert_eq!(registry.get(tenant_a), Some(ComboTargetId(100)));
    assert_eq!(registry.get(tenant_b), Some(ComboTargetId(200)));

    registry.invalidate(&tenant_a);
    assert_eq!(registry.get(tenant_a), None);
    assert_eq!(registry.get(tenant_b), Some(ComboTargetId(200)));
}

#[test]
fn test_session_affinity_enforces_capacity_bound() {
    let registry = SessionAffinityRegistry::with_capacity_limit(8);
    for i in 0..32u64 {
        let key = SessionAffinityKey {
            api_key_id: Some(ApiKeyId(1)),
            session_hash: i,
            combo_id: ComboId(505),
        };
        registry.set(key, ComboTargetId(i as i64));
        assert!(
            registry.len() <= 8,
            "registry exceeded capacity bound: {}",
            registry.len()
        );
    }
    let newest = SessionAffinityKey {
        api_key_id: Some(ApiKeyId(1)),
        session_hash: 31,
        combo_id: ComboId(505),
    };
    assert_eq!(registry.get(newest), Some(ComboTargetId(31)));
}
