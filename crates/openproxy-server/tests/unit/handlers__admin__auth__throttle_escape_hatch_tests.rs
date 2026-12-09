use super::*;
use crate::state::AppState;

async fn test_state() -> AppState {
    let dir = openproxy_db::testing::TempDir::new("admin-throttle-test").expect("mkdir");
    let _ = &dir;
    let pool = std::sync::Arc::new(openproxy_db::DbPool::test_pool().expect("open"));
    let mk = openproxy_db::MasterKey::generate().unwrap();
    let adapters = std::sync::Arc::new(parking_lot::RwLock::new(std::sync::Arc::new(
        openproxy_adapters::adapters::builtin_adapters(),
    )));
    AppState::for_test(
        openproxy_core::AppConfig::default(),
        pool,
        std::sync::Arc::new(mk),
        adapters,
    )
}

/// Audit H-11: a blocked IP with a CACHED valid key must pass the
/// throttle (shared-NAT lockout), while unknown keys and headerless
/// requests stay blocked without a database lookup.
#[tokio::test]
async fn blocked_ip_with_cached_valid_key_passes_throttle() {
    let state = test_state().await;
    let ip: std::net::IpAddr = "203.0.113.90".parse().unwrap();

    // Seed + cache a valid manage key.
    let plaintext = format!("op_live_admin_ok_{}", std::process::id());
    {
        let w = state.db_pool().writer();
        let key_hash = openproxy_core::api_keys::hash_key(&plaintext);
        w.execute(
            "INSERT OR REPLACE INTO api_keys (key_hash, key_prefix, label, scopes_json, created_by) \
             VALUES (?1, ?2, 'throttle', '[\"manage\"]', 'throttle-test')",
            rusqlite::params![key_hash, &plaintext[..plaintext.len().min(12)]],
        )
        .expect("insert key");
    }
    let key = openproxy_core::api_keys::get_by_hash(
        &state.db_pool().writer(),
        &openproxy_core::api_keys::hash_key(&plaintext),
    )
    .expect("fetch key")
    .expect("key present");
    state.cache_api_key_if_epoch(std::sync::Arc::new(key), state.api_key_cache_epoch());

    // Not blocked yet: everything passes.
    assert!(admin_throttle_allows(&state, &HeaderMap::new(), ip));

    // Trip the throttle for this IP.
    for _ in 0..ADMIN_AUTH_MAX_FAILURES {
        state.admin_limiter().record_failure(ip);
    }
    assert!(state.admin_limiter().is_blocked(ip));

    // Headerless and unknown-key requests are blocked (fast 429).
    assert!(!admin_throttle_allows(&state, &HeaderMap::new(), ip));
    let mut bad = HeaderMap::new();
    bad.insert(
        "authorization",
        "Bearer op_live_unknownkey".parse().unwrap(),
    );
    assert!(!admin_throttle_allows(&state, &bad, ip));

    // The cached valid key passes the throttle and would clear the
    // budget through record_success in the middleware.
    let mut good = HeaderMap::new();
    good.insert(
        "authorization",
        format!("Bearer {plaintext}").parse().unwrap(),
    );
    assert!(
        admin_throttle_allows(&state, &good, ip),
        "cached valid key must pass while blocked"
    );
}
