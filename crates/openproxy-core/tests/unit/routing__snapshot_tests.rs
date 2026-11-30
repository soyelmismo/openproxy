//! Parity: the snapshot path must return the same `RoutingPlan` as the
//! SQL path for the same DB state. Every test seeds through the writer,
//! then resolves both ways and compares structurally (debug format is
//! enough — the plan carries no timestamps).
use super::*;
use crate::providers::{self, AuthType, ProviderFormat};
use openproxy_db::combos;
use openproxy_types::combos::Strategy;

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
