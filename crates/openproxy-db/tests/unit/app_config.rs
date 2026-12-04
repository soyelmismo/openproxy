use super::*;
use crate::conn::DbPool;

#[test]
fn timeouts_roundtrip_through_db() {
    let pool = DbPool::test_pool_with_prefix("openproxy-appcfg-test").unwrap();
    let original = TimeoutsConfig {
        connect_ms: 1234,
        request_send_ms: 5678,
        ttft_ms: 91011,
        idle_chunk_ms: 121_314,
        total_ms: 600_000,
    };
    {
        let w = pool.writer();
        save_timeouts_to_db(&w, &original, 1_700_000_000).unwrap();
    }
    let read_back = {
        let w = pool.writer();
        load_timeouts_override_from_db(&w).unwrap()
    };
    assert_eq!(read_back, Some(original));
}

#[test]
fn recording_ttl_roundtrip_through_db() {
    let pool = DbPool::test_pool_with_prefix("openproxy-appcfg-ttl").unwrap();
    {
        let w = pool.writer();
        save_recording_ttl_to_db(&w, 123, 1_700_000_002).unwrap();
    }
    let got = {
        let w = pool.writer();
        load_recording_ttl_from_db(&w).unwrap()
    };
    assert_eq!(got, Some(123));
}

#[test]
fn pii_config_roundtrip_through_db() {
    let pool = DbPool::test_pool_with_prefix("openproxy-appcfg-pii").unwrap();
    let original = PiiConfig {
        pii_enabled: true,
        pii_reversible: true,
        pii_redact_logs: false,
        pii_entities: vec![PiiEntity::Email, PiiEntity::CreditCard, PiiEntity::Secret],
    };
    {
        let w = pool.writer();
        save_pii_config_to_db(&w, &original, 1_700_000_003).unwrap();
    }
    let got = {
        let w = pool.writer();
        load_pii_config_from_db(&w).unwrap()
    };
    assert_eq!(got, Some(original));

    // Legacy per-flag rows must coexist with the packed pii_config row.
    {
        let w = pool.writer();
        let count: i64 = w
            .query_row(
                "SELECT COUNT(*) FROM app_config WHERE key IN ('pii_config', 'pii_enabled', 'pii_reversible', 'pii_redact_logs', 'pii_entities')",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 5);
    }
}

#[test]
fn notifications_enabled_roundtrip_through_db() {
    let pool = DbPool::test_pool_with_prefix("openproxy-appcfg-notif").unwrap();

    // Default is true even when no row exists yet
    {
        let w = pool.writer();
        let got = load_notifications_enabled_from_db(&w).unwrap();
        assert_eq!(got, Some(true));
    }

    // Save false
    {
        let w = pool.writer();
        save_notifications_enabled_to_db(&w, false, 1_700_000_004).unwrap();
    }
    {
        let w = pool.writer();
        let got = load_notifications_enabled_from_db(&w).unwrap();
        assert_eq!(got, Some(false));
    }

    // Save true again
    {
        let w = pool.writer();
        save_notifications_enabled_to_db(&w, true, 1_700_000_005).unwrap();
    }
    {
        let w = pool.writer();
        let got = load_notifications_enabled_from_db(&w).unwrap();
        assert_eq!(got, Some(true));
    }
}

#[test]
fn max_free_proxies_resolution_prefers_configured_then_env_then_default() {
    assert_eq!(resolve_max_free_proxies(None, None), 5_000);
    assert_eq!(resolve_max_free_proxies(None, Some(12_345)), 12_345);
    assert_eq!(resolve_max_free_proxies(Some(25_000), Some(12_345)), 25_000);
    assert_eq!(
        resolve_max_free_proxies(Some(0), None),
        MAX_FREE_PROXIES_MIN
    );
    assert_eq!(
        resolve_max_free_proxies(None, Some(2_000_000)),
        MAX_FREE_PROXIES_MAX
    );
}

#[test]
fn max_free_proxies_persisted_value_roundtrips() {
    let pool = DbPool::test_pool_with_prefix("openproxy-appcfg-pool-limit").unwrap();
    {
        let w = pool.writer();
        save_max_free_proxies(&w, 25_000).unwrap();
    }
    let got = {
        let w = pool.writer();
        load_max_free_proxies_override(&w).unwrap()
    };
    assert_eq!(got, Some(25_000));
}
