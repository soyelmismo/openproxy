//! Parity: the snapshot path must return the same `RoutingPlan` as the
//! SQL path for the same DB state. Every test seeds through the writer,
//! then resolves both ways and compares structurally (debug format is
//! enough — the plan carries no timestamps).
use super::*;
use crate::providers::{self, AuthType, ProviderFormat};
use openproxy_db::combos;
use openproxy_types::combos::Strategy;

static SNAP_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn fresh_pool() -> DbPool {
    DbPool::test_pool_with_prefix("openproxy-snap-test").expect("open pool")
}

fn seed_provider(conn: &rusqlite::Connection, id: &str) {
    providers::create(
        conn,
        providers::NewProvider {
            id: &ProviderId::new(id),
            name: id,
            base_url: "https://example.com",
            auth_type: AuthType::Bearer,
            format: ProviderFormat::Openai,
            extra_headers_json: None,
            auto_activate_keyword: None,
            rate_limit_scope: RateLimitScope::Account,
        },
    )
    .expect("seed provider");
}

fn seed_model(conn: &rusqlite::Connection, provider: &str, model_id: &str) {
    conn.execute(
        "INSERT INTO models(provider_id, model_id, target_format) \
         VALUES (?1, ?2, 'openai')",
        rusqlite::params![provider, model_id],
    )
    .expect("seed model");
}

fn seed_healthy_account(conn: &rusqlite::Connection, provider_id: &str) {
    conn.execute(
        "INSERT INTO accounts(provider_id, api_key_encrypted, health_status) \
         VALUES (?1, X'00', 'healthy')",
        rusqlite::params![provider_id],
    )
    .expect("seed account");
}

/// The snapshot is process-global; each test gets its own DbPool but the
/// snapshot only rebuilds when *its* pool's data_version moves. To keep
/// tests hermetic we resolve through `resolve_with_options_snap(pool,…)`
/// which always probes the passed pool — a test that wrote rows sees
/// them because the writer's commits bump data_version on any reader.
#[test]
fn snapshot_direct_model_matches_sql() {
    let _guard = SNAP_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let pool = fresh_pool();
    let conn = pool.writer();
    seed_provider(&conn, "openrouter");
    seed_healthy_account(&conn, "openrouter");
    seed_model(&conn, "openrouter", "m1");

    // Direct dispatch requires the provider prefix: both resolvers must
    // agree on the synthetic-combo plan for the prefixed bare id.
    let sql = super::super::resolve(&conn, "openrouter/m1").expect("sql resolve");
    let snap = resolve_with_options_snap(&pool, "openrouter/m1", None, None).expect("snap resolve");
    assert_eq!(format!("{sql:?}"), format!("{snap:?}"));
}

#[test]
fn snapshot_bare_name_combo_first_matches_sql() {
    let _guard = SNAP_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let pool = fresh_pool();
    let conn = pool.writer();
    seed_provider(&conn, "openrouter");
    seed_healthy_account(&conn, "openrouter");
    seed_model(&conn, "openrouter", "m1");
    let combo_id = combos::create_combo(&conn, "m1", Strategy::Priority, 1).expect("combo");
    let model_row: i64 = conn
        .query_row("SELECT id FROM models WHERE model_id = 'm1'", [], |r| {
            r.get(0)
        })
        .unwrap();
    conn.execute(
        "INSERT INTO combo_targets(combo_id, provider_id, model_row_id, priority_order) \
         VALUES (?1, 'openrouter', ?2, 0)",
        rusqlite::params![combo_id.0, model_row],
    )
    .expect("target");

    // Bare name with a same-named combo → the combo, on both resolvers.
    let sql = super::super::resolve(&conn, "m1").expect("sql resolve");
    let snap = resolve_with_options_snap(&pool, "m1", None, None).expect("snap resolve");
    assert_eq!(format!("{sql:?}"), format!("{snap:?}"));
    assert!(matches!(snap, RoutingPlan::Combo { .. }));
}

#[test]
fn snapshot_provider_prefix_matches_sql() {
    let _guard = SNAP_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let pool = fresh_pool();
    let conn = pool.writer();
    seed_provider(&conn, "p1");
    seed_provider(&conn, "p2");
    seed_healthy_account(&conn, "p2");
    seed_model(&conn, "p2", "x");

    let sql = super::super::resolve(&conn, "p2/x").expect("sql resolve");
    let snap = resolve_with_options_snap(&pool, "p2/x", None, None).expect("snap resolve");
    assert_eq!(format!("{sql:?}"), format!("{snap:?}"));
}

#[test]
fn snapshot_not_found_matches_sql() {
    let _guard = SNAP_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let pool = fresh_pool();
    let conn = pool.writer();
    seed_provider(&conn, "openrouter");
    seed_model(&conn, "openrouter", "real");

    let sql = super::super::resolve(&conn, "ghost").expect("sql resolve");
    let snap = resolve_with_options_snap(&pool, "ghost", None, None).expect("snap resolve");
    assert_eq!(format!("{sql:?}"), format!("{snap:?}"));
}

#[test]
fn snapshot_inactive_provider_returns_not_found() {
    let _guard = SNAP_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let pool = fresh_pool();
    let conn = pool.writer();
    seed_provider(&conn, "openrouter");
    seed_model(&conn, "openrouter", "m1");
    providers::set_active(&conn, &ProviderId::new("openrouter"), false).expect("deactivate");

    let snap = resolve_with_options_snap(&pool, "m1", None, None).expect("snap resolve");
    assert!(matches!(snap, RoutingPlan::NotFound { .. }));
}

#[test]
fn snapshot_rebuild_picks_up_new_rows() {
    let _guard = SNAP_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let pool = fresh_pool();
    let conn = pool.writer();
    seed_provider(&conn, "openrouter");
    // First resolve builds the snapshot without the model.
    let first =
        resolve_with_options_snap(&pool, "openrouter/late-model", None, None).expect("snap");
    assert!(matches!(first, RoutingPlan::NotFound { .. }));
    // Commit a row on the writer: data_version moves, next probe rebuilds.
    seed_model(&conn, "openrouter", "late-model");
    let second =
        resolve_with_options_snap(&pool, "openrouter/late-model", None, None).expect("snap");
    assert!(matches!(second, RoutingPlan::Combo { .. }));
}

#[test]
fn snapshot_combo_targets_respect_cooldown() {
    let _guard = SNAP_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let pool = fresh_pool();
    let conn = pool.writer();
    seed_provider(&conn, "openrouter");
    seed_healthy_account(&conn, "openrouter");
    seed_model(&conn, "openrouter", "m1");
    let combo_id = combos::create_combo(&conn, "c", Strategy::Priority, 1).expect("combo");
    let model_row: i64 = conn
        .query_row("SELECT id FROM models WHERE model_id = 'm1'", [], |r| {
            r.get(0)
        })
        .unwrap();
    conn.execute(
        "INSERT INTO combo_targets(combo_id, provider_id, model_row_id, priority_order) \
         VALUES (?1, 'openrouter', ?2, 0)",
        rusqlite::params![combo_id.0, model_row],
    )
    .expect("target");
    // Cool the target far in the future.
    let tid: i64 = conn
        .query_row("SELECT id FROM combo_targets LIMIT 1", [], |r| r.get(0))
        .unwrap();
    conn.execute(
        "INSERT INTO target_cooldowns(combo_target_id, cooldown_until) \
         VALUES (?1, '2999-01-01 00:00:00')",
        rusqlite::params![tid],
    )
    .expect("cooldown");

    let snap = resolve_with_options_snap(&pool, "combo:c", None, None).expect("snap");
    let RoutingPlan::Combo { targets, .. } = snap else {
        panic!("expected combo plan");
    };
    assert!(
        targets.is_empty(),
        "cooled-down target must be filtered like list_targets"
    );
}

#[test]
fn snapshot_detects_external_writer() {
    let _guard = SNAP_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // A commit through a foreign connection — the sqlite3 CLI case —
    // cannot touch the writer hooks or epochs. The file-version probe
    // must still force a rebuild.
    let pool = fresh_pool();
    {
        let conn = pool.writer();
        seed_provider(&conn, "openrouter");
        seed_healthy_account(&conn, "openrouter");
    }

    let first = resolve_with_options_snap(&pool, "openrouter/ext-model", None, None).expect("snap");
    assert!(matches!(first, RoutingPlan::NotFound { .. }));

    // Foreign handle on the same file: no hooks, no epoch bumps.
    let external = rusqlite::Connection::open(pool.path()).expect("external conn");
    external
        .execute_batch("PRAGMA busy_timeout = 5000;")
        .expect("busy timeout");
    external
        .execute(
            "INSERT INTO models(provider_id, model_id, target_format) \
             VALUES ('openrouter', 'ext-model', 'openai')",
            [],
        )
        .expect("external insert");
    drop(external);
    // Simulate expiration of the amortized external-writer check interval so the
    // probe runs immediately in this unit test.
    LAST_EXTERNAL_CHECK.store(0, Ordering::Release);

    let second =
        resolve_with_options_snap(&pool, "openrouter/ext-model", None, None).expect("snap");
    assert!(
        matches!(second, RoutingPlan::Combo { .. }),
        "external commit must invalidate the snapshot"
    );
}

#[test]
fn snapshot_lookup_model_by_row_id_no_deadlock_while_holding_reader() {
    let _guard = SNAP_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = openproxy_db::testing::TempDir::new("openproxy-snap-unit-nodl").expect("temp dir");
    let db_path = dir.path().join("test.db");
    let pool = DbPool::open_with_readers(&db_path, 1).expect("open 1-reader pool");
    let row_id = {
        let mut conn = pool.writer();
        openproxy_db::migrations::run(&mut conn).expect("migrations");
        seed_provider(&conn, "openrouter");
        seed_healthy_account(&conn, "openrouter");
        seed_model(&conn, "openrouter", "m-nodl-unit");
        conn.query_row(
            "SELECT id FROM models WHERE provider_id = 'openrouter' AND model_id = 'm-nodl-unit'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .expect("read model row id")
    };

    // Warm snapshot.
    let warmed = resolve_with_options_snap(&pool, "openrouter/m-nodl-unit", None, None)
        .expect("warm snapshot");
    assert!(matches!(warmed, RoutingPlan::Combo { .. }));

    let (tx, rx) = std::sync::mpsc::channel();
    let worker_pool = pool;
    std::thread::spawn(move || {
        // Hold the ONLY reader in the 1-reader pool across both fresh and stale lookups.
        let _reader = worker_pool.reader();
        let hit = lookup_model_by_row_id(&worker_pool, ModelRowId(row_id));
        assert_eq!(
            hit,
            Some((ProviderId::new("openrouter"), "m-nodl-unit".to_string())),
            "fresh cache must return Some without re-acquiring reader"
        );

        // Bump routing_config_epoch via writer (WAL allows concurrent writer + reader).
        {
            let w = worker_pool.writer();
            w.execute(
                "UPDATE models SET display_name = 'stale' WHERE id = ?1",
                rusqlite::params![row_id],
            )
            .expect("bump config epoch");
        }
        let stale = lookup_model_by_row_id(&worker_pool, ModelRowId(row_id));
        assert_eq!(
            stale, None,
            "stale config_epoch must return None immediately without calling pool.reader()"
        );
        drop(_reader);
        let _ = tx.send(());
    });

    rx.recv_timeout(std::time::Duration::from_secs(5))
        .expect("lookup_model_by_row_id deadlocked while holding sole ReaderGuard");
}

#[test]
fn snapshot_cooldown_bump_reuses_catalog_arc_without_rebuild() {
    let _guard = SNAP_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let pool = fresh_pool();
    let target_id = {
        let conn = pool.writer();
        seed_provider(&conn, "openrouter");
        seed_healthy_account(&conn, "openrouter");
        seed_model(&conn, "openrouter", "m-arc-reuse");
        let combo_id = combos::create_combo(&conn, "c-arc", Strategy::Priority, 1).expect("combo");
        let model_row: i64 = conn
            .query_row(
                "SELECT id FROM models WHERE model_id = 'm-arc-reuse'",
                [],
                |r| r.get(0),
            )
            .expect("model row");
        conn.execute(
            "INSERT INTO combo_targets(combo_id, provider_id, model_row_id, priority_order) VALUES (?1, 'openrouter', ?2, 0)",
            rusqlite::params![combo_id.0, model_row],
        )
        .expect("target");
        conn.query_row("SELECT id FROM combo_targets LIMIT 1", [], |r| {
            r.get::<_, i64>(0)
        })
        .expect("target id")
    };

    let before = get_snapshot(&pool).expect("initial snapshot");
    let config_before = openproxy_db::routing_config_epoch();

    {
        let conn = pool.writer();
        conn.execute(
            "INSERT INTO target_cooldowns(combo_target_id, cooldown_until) VALUES (?1, '2999-01-01 00:00:00')",
            rusqlite::params![target_id],
        )
        .expect("cooldown");
    }
    assert_eq!(
        openproxy_db::routing_config_epoch(),
        config_before,
        "cooldown write must not touch config epoch"
    );

    // Expire debounce window so the cooldown overlay refreshes immediately.
    LAST_REBUILT.store(0, Ordering::Release);
    let after = get_snapshot(&pool).expect("post-cooldown snapshot");
    assert!(
        Arc::ptr_eq(&before.catalog, &after.catalog),
        "cooldown-only epoch bump must reuse Arc<CatalogSnapshot> without full catalog rebuild"
    );
    assert!(
        !Arc::ptr_eq(&before.cooldowns, &after.cooldowns),
        "cooldown-only epoch bump must swap Arc<CooldownOverlay>"
    );

    let plan = resolve_with_options_snap(&pool, "combo:c-arc", None, None).expect("plan");
    let RoutingPlan::Combo { targets, .. } = plan else {
        panic!("expected combo plan");
    };
    assert!(
        targets.is_empty(),
        "refreshed cooldown overlay must filter cooled-down target"
    );
}
