use super::*;

#[test]
fn roundtrip_real_signature_and_reject_sentinel() {
    let scope = "gemini:1";
    let id = "call_test_sig_cache_1";
    cache_thought_signature_scoped("", id, "real_sig_abc123");
    assert!(get_cached_thought_signature_scoped("", id).is_none());

    cache_thought_signature_scoped(scope, id, "skip_thought_signature_validator");
    assert!(get_cached_thought_signature_scoped(scope, id).is_none());

    cache_thought_signature_scoped(scope, id, "real_sig_abc123");
    assert_eq!(
        get_cached_thought_signature_scoped(scope, id).as_deref(),
        Some("real_sig_abc123")
    );
}

#[test]
fn eviction_removes_oldest_entries_and_preserves_newest() {
    let now = Instant::now();
    let scope = "gemini:evict_test";
    // Insert an old entry and a brand-new entry directly to test oldest-first eviction
    let old_key = "call_evict_test_oldest";
    let new_key = "call_evict_test_newest";
    THOUGHT_SIGNATURE_CACHE.insert(
        (scope.to_string(), old_key.to_string()),
        CachedSignature {
            signature: "old_sig_value_12345".to_string(),
            inserted_at: now.checked_sub(Duration::from_secs(1800)).unwrap_or(now),
        },
    );
    // Fill up to MAX_CACHE_ENTRIES with intermediate timestamps
    let mut temp_keys = Vec::new();
    let current_len = THOUGHT_SIGNATURE_CACHE.len();
    let needed = MAX_CACHE_ENTRIES.saturating_sub(current_len);
    for i in 0..needed {
        let k = (scope.to_string(), format!("call_evict_filler_{i}"));
        THOUGHT_SIGNATURE_CACHE.insert(
            k.clone(),
            CachedSignature {
                signature: format!("filler_sig_{i}"),
                inserted_at: now.checked_sub(Duration::from_secs(600)).unwrap_or(now),
            },
        );
        temp_keys.push(k);
    }

    // Inserting a new signature at capacity triggers oldest-first eviction
    cache_thought_signature_scoped(scope, new_key, "newest_sig_value_99999");

    assert!(
        get_cached_thought_signature_scoped(scope, old_key).is_none(),
        "oldest entry must be evicted first"
    );
    assert_eq!(
        get_cached_thought_signature_scoped(scope, new_key).as_deref(),
        Some("newest_sig_value_99999"),
        "newly inserted entry must be preserved"
    );

    // Cleanup test entries
    THOUGHT_SIGNATURE_CACHE.remove(&(scope.to_string(), new_key.to_string()));
    for k in temp_keys {
        THOUGHT_SIGNATURE_CACHE.remove(&k);
    }
}

#[test]
fn thought_signature_scope_isolation_and_empty_scope_rejected() {
    let call_id = "call_wave4_scope_isolation";
    let sig_a = "a".repeat(64);
    let sig_b = "b".repeat(64);

    // Empty scope must be rejected on both write and read.
    cache_thought_signature_scoped("", call_id, &sig_a);
    assert!(get_cached_thought_signature_scoped("", call_id).is_none());
    cache_thought_signature_scoped("   ", call_id, &sig_a);
    assert!(get_cached_thought_signature_scoped("   ", call_id).is_none());

    // Distinct scopes with the same call_id must stay isolated.
    cache_thought_signature_scoped("gemini:1", call_id, &sig_a);
    cache_thought_signature_scoped("gemini:2", call_id, &sig_b);
    assert_eq!(
        get_cached_thought_signature_scoped("gemini:1", call_id).as_deref(),
        Some(sig_a.as_str())
    );
    assert_eq!(
        get_cached_thought_signature_scoped("gemini:2", call_id).as_deref(),
        Some(sig_b.as_str())
    );

    THOUGHT_SIGNATURE_CACHE.remove(&("gemini:1".to_string(), call_id.to_string()));
    THOUGHT_SIGNATURE_CACHE.remove(&("gemini:2".to_string(), call_id.to_string()));
}
