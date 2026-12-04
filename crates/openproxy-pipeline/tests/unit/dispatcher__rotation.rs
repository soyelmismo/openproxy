use super::*;

// Guard adquirido una vez y pasado por deref (`&*guard`), nunca re-locked
// (AGENTS.md §4.3). Los seeds van por SQL directo porque `openproxy-db` no
// expone `free_proxies::insert`.
#[test]
fn apply_proxy_rotation_marks_proxy_dead_on_connect_error() {
    let pool =
        openproxy_db::DbPool::test_pool_with_prefix("openproxy-rotation-test").expect("open pool");

    let conn_arc = std::sync::Arc::new(parking_lot::Mutex::new(
        pool.open_connection().expect("open extra connection"),
    ));

    let provider_id = openproxy_types::ids::ProviderId::new("rot-test");
    {
        let c = conn_arc.lock();
        // Proxies sembrados antes que el provider para que la FK
        // `current_proxy_id` → `free_proxies.id` se satisfaga al actualizar.
        c.execute(
            "INSERT INTO free_proxies (id, source, host, port, type, status) \
             VALUES ('bad-1', 'custom', 'bad-host', 9999, 'http', 'alive')",
            [],
        )
        .expect("seed bad proxy");
        c.execute(
            "INSERT INTO free_proxies (id, source, host, port, type, status) \
             VALUES ('cand-1', 'custom', 'cand-host', 8080, 'http', 'alive')",
            [],
        )
        .expect("seed alive candidate");

        openproxy_db::providers::create(
            &c,
            openproxy_db::providers::NewProvider {
                id: &provider_id,
                name: "rot-test",
                base_url: "https://example.com",
                auth_type: openproxy_types::providers::AuthType::Bearer,
                format: openproxy_types::providers::ProviderFormat::Openai,
                extra_headers_json: None,
                auto_activate_keyword: None,
                rate_limit_scope: openproxy_types::providers::RateLimitScope::Account,
            },
        )
        .expect("seed provider");
        c.execute(
            "UPDATE providers SET use_proxies = 1, \
             proxy_rotation_errors = 'connect_error,timeout', \
             proxy_rotation_mode = 'global', \
             current_proxy_id = 'bad-1' WHERE id = ?1",
            rusqlite::params![provider_id.as_str()],
        )
        .expect("enable provider proxies");
    }

    let had_candidate = {
        let c = conn_arc.lock();
        apply_proxy_rotation(ProxyRotationArgs {
            conn: &c,
            provider_id: &provider_id,
            bad_proxy: "bad-1",
            trigger: ProxyRotationTrigger::ConnectError,
            is_per_account: false,
            account_id: None,
            cooldown_ms: Some(60_000),
        })
    };

    let c = conn_arc.lock();
    let (status_1, failures_1): (String, i64) = c
        .query_row(
            "SELECT status, consecutive_failures FROM free_proxies WHERE id = 'bad-1'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .expect("proxy 'bad-1' must exist");
    assert_eq!(
        status_1, "alive",
        "1st ConnectError must keep proxy alive for other providers"
    );
    assert_eq!(
        failures_1, 1,
        "1st ConnectError must increment consecutive_failures to 1"
    );

    let cooldown_count: i64 = c
        .query_row(
            "SELECT COUNT(*) FROM provider_proxy_cooldowns \
             WHERE provider_id = ?1 AND proxy_id = 'bad-1'",
            rusqlite::params![provider_id.as_str()],
            |r| r.get(0),
        )
        .expect("count cooldowns");
    assert_eq!(
        cooldown_count, 1,
        "cooldown row must be inserted for (provider, bad_proxy)"
    );

    let cleared_provider: Option<String> = c
        .query_row(
            "SELECT current_proxy_id FROM providers WHERE id = ?1",
            rusqlite::params![provider_id.as_str()],
            |r| r.get(0),
        )
        .expect("provider current_proxy_id");
    assert!(
        cleared_provider.is_none(),
        "current_proxy_id must be cleared after non-per-account rotation"
    );

    assert!(
        had_candidate,
        "with an alive seed, get_candidate_proxies_for_provider must return a candidate"
    );

    // 2nd ConnectError still keeps proxy alive
    let _ = apply_proxy_rotation(ProxyRotationArgs {
        conn: &c,
        provider_id: &provider_id,
        bad_proxy: "bad-1",
        trigger: ProxyRotationTrigger::ConnectError,
        is_per_account: false,
        account_id: None,
        cooldown_ms: Some(60_000),
    });
    let (status_2, failures_2): (String, i64) = c
        .query_row(
            "SELECT status, consecutive_failures FROM free_proxies WHERE id = 'bad-1'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .expect("proxy 'bad-1' after 2nd failure");
    assert_eq!(status_2, "alive");
    assert_eq!(failures_2, 2);

    // 3rd consecutive ConnectError reaches CONSECUTIVE_FAILURES_TO_KILL and marks dead
    let _ = apply_proxy_rotation(ProxyRotationArgs {
        conn: &c,
        provider_id: &provider_id,
        bad_proxy: "bad-1",
        trigger: ProxyRotationTrigger::ConnectError,
        is_per_account: false,
        account_id: None,
        cooldown_ms: Some(60_000),
    });
    let (status_3, failures_3): (String, i64) = c
        .query_row(
            "SELECT status, consecutive_failures FROM free_proxies WHERE id = 'bad-1'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .expect("proxy 'bad-1' after 3rd failure");
    assert_eq!(
        status_3, "dead",
        "3rd consecutive ConnectError must mark proxy dead"
    );
    assert_eq!(
        failures_3,
        openproxy_db::free_proxies::CONSECUTIVE_FAILURES_TO_KILL
    );

    drop(c);
}

#[test]
fn test_direct_first_rotation_eagerly_assigns_candidate() {
    let pool = openproxy_db::DbPool::test_pool_with_prefix("openproxy-direct-first-test")
        .expect("open pool");

    let conn_arc = std::sync::Arc::new(parking_lot::Mutex::new(
        pool.open_connection().expect("open connection"),
    ));

    let provider_id = openproxy_types::ids::ProviderId::new("df-test");
    {
        let c = conn_arc.lock();
        c.execute(
            "INSERT INTO free_proxies (id, source, host, port, type, status) \
             VALUES ('cand-1', 'custom', 'host-1', 8080, 'http', 'alive'), \
                    ('cand-2', 'custom', 'host-2', 8080, 'http', 'alive')",
            [],
        )
        .expect("seed proxies");

        openproxy_db::providers::create(
            &c,
            openproxy_db::providers::NewProvider {
                id: &provider_id,
                name: "df-test",
                base_url: "https://example.com",
                auth_type: openproxy_types::providers::AuthType::Bearer,
                format: openproxy_types::providers::ProviderFormat::Openai,
                extra_headers_json: None,
                auto_activate_keyword: None,
                rate_limit_scope: openproxy_types::providers::RateLimitScope::Account,
            },
        )
        .expect("seed provider");

        c.execute(
            "UPDATE providers SET use_proxies = 1, direct_first = 1, \
             proxy_rotation_errors = '429,connect_error,timeout', \
             proxy_rotation_mode = 'global' WHERE id = ?1",
            rusqlite::params![provider_id.as_str()],
        )
        .expect("enable direct_first");
    }

    // Initially with direct_first, get_or_assign_provider_proxy returns None (direct host connection)
    {
        let c = conn_arc.lock();
        let initial_proxy =
            openproxy_db::free_proxies::get_or_assign_provider_proxy(&c, &provider_id, None)
                .expect("get_or_assign");
        assert_eq!(
            initial_proxy, None,
            "direct_first must return None initially (using direct IP)"
        );
    }

    // Direct IP encounters error: assign proxy from pool
    {
        let c = conn_arc.lock();
        let assigned = openproxy_db::free_proxies::assign_new_proxy(&c, &provider_id, None, false)
            .expect("assign proxy");
        assert!(assigned.is_some(), "must assign candidate from pool");

        let current: Option<String> = c
            .query_row(
                "SELECT current_proxy_id FROM providers WHERE id = ?1",
                rusqlite::params![provider_id.as_str()],
                |r| r.get(0),
            )
            .expect("current_proxy_id");
        assert!(current.is_some(), "current_proxy_id must be bound");
        let bound_id = current.unwrap();

        // When bound proxy fails, apply_proxy_rotation eagerly assigns next candidate
        let rotated = apply_proxy_rotation(ProxyRotationArgs {
            conn: &c,
            provider_id: &provider_id,
            bad_proxy: &bound_id,
            trigger: ProxyRotationTrigger::ConnectError,
            is_per_account: false,
            account_id: None,
            cooldown_ms: Some(60_000),
        });
        assert!(rotated, "rotation must succeed and assign next candidate");

        let new_current: Option<String> = c
            .query_row(
                "SELECT current_proxy_id FROM providers WHERE id = ?1",
                rusqlite::params![provider_id.as_str()],
                |r| r.get(0),
            )
            .expect("new current_proxy_id");
        assert!(new_current.is_some());
        assert_ne!(
            new_current.as_deref(),
            Some(bound_id.as_str()),
            "must rotate to different candidate"
        );
    }
}
