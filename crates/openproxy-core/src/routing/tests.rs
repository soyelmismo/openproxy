use super::*;
use openproxy_db::conn::DbPool;

use crate::providers::{self, AuthType, ProviderFormat};
use std::path::PathBuf;

/// Fresh on-disk pool with migrations applied. Unique tempdir per
/// test to avoid `WAL`-file collisions in parallel runs.
fn fresh_pool() -> (DbPool, PathBuf) {
    let pool = DbPool::test_pool_with_prefix("openproxy-routing-test").expect("open pool");
    let path = pool.path().to_path_buf();
    (pool, path)
}

fn seed_provider(conn: &Connection, id: &str) {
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
            rate_limit_scope: crate::providers::RateLimitScope::Account,
        },
    )
    .expect("seed provider");
}

/// Insert a model row directly (the helper in the combos test
/// module is private). Returns the row id.
fn seed_model(conn: &Connection, provider: &str, model_id: &str) -> ModelRowId {
    conn.execute(
        "INSERT INTO models(provider_id, model_id, target_format) \
         VALUES (?1, ?2, 'openai')",
        rusqlite::params![provider, model_id],
    )
    .expect("seed model");
    let id: i64 = conn
        .query_row("SELECT last_insert_rowid()", [], |r| r.get(0))
        .expect("last_insert_rowid");
    ModelRowId(id)
}

/// Insert a healthy account directly so the resolver can pick one.
fn seed_healthy_account(conn: &Connection, provider_id: &str) -> AccountId {
    conn.execute(
        "INSERT INTO accounts(provider_id, api_key_encrypted, health_status) \
         VALUES (?1, X'00', 'healthy')",
        rusqlite::params![provider_id],
    )
    .expect("seed account");
    let id: i64 = conn
        .query_row("SELECT last_insert_rowid()", [], |r| r.get(0))
        .expect("last_insert_rowid");
    AccountId(id)
}

#[test]
fn resolve_direct_model_returns_plan() {
    let (pool, _path) = fresh_pool();
    let conn = pool.writer();
    seed_provider(&conn, "openrouter");
    seed_healthy_account(&conn, "openrouter");
    let model_row = seed_model(&conn, "openrouter", "anthropic/claude-3.5");

    // Direct dispatch needs the explicit provider prefix.
    let plan = resolve(&conn, "openrouter/anthropic/claude-3.5").expect("resolve");
    let RoutingPlan::Combo { targets, .. } = plan else {
        panic!("expected Combo, got {plan:?}");
    };
    assert_eq!(targets[0].provider_id, ProviderId::new("openrouter"));
    assert_eq!(targets[0].model_row_id, Some(model_row));
    assert!(
        targets[0].account_id.is_none(),
        "resolver always uses auto-rotation"
    );
}

#[test]
fn resolve_combo_with_prefix() {
    let (pool, _path) = fresh_pool();
    let conn = pool.writer();
    let combo_id = combos::create_combo(&conn, "smart", Strategy::Priority, 1).expect("create");

    let plan = resolve(&conn, "combo:smart").expect("resolve");
    let RoutingPlan::Combo {
        combo_id: got_id,
        combo_name,
        ..
    } = plan
    else {
        panic!("expected Combo, got {plan:?}");
    };
    assert_eq!(got_id, combo_id);
    assert_eq!(combo_name, "smart");
}

#[test]
fn resolve_combo_without_prefix() {
    let (pool, _path) = fresh_pool();
    let conn = pool.writer();
    let combo_id = combos::create_combo(&conn, "smart", Strategy::Priority, 1).expect("create");

    let plan = resolve(&conn, "smart").expect("resolve");
    let RoutingPlan::Combo {
        combo_id: got_id,
        combo_name,
        ..
    } = plan
    else {
        panic!("expected Combo, got {plan:?}");
    };
    assert_eq!(got_id, combo_id);
    assert_eq!(combo_name, "smart");
}

#[test]
fn resolve_combo_wins_bare_name_and_bare_without_combo_fails() {
    // A combo may share its name with a live model id. Resolution is
    // deterministic and combo-first for bare names: the same model_id can
    // live in many providers, so a bare name must never dispatch to one
    // of them by row-id luck. The combo owns the bare name; the model is
    // reachable through its explicit `openrouter/...` prefix.
    let (pool, _path) = fresh_pool();
    let conn = pool.writer();
    seed_provider(&conn, "openrouter");
    seed_healthy_account(&conn, "openrouter");
    let model_row = seed_model(&conn, "openrouter", "deepseek-v4.1-flash");
    let combo_id = combos::create_combo(&conn, "deepseek-v4.1-flash", Strategy::Priority, 1)
        .expect("same-name combo is allowed (uniqueness is per-table)");

    // Bare name → the combo, never the model row.
    let plan = resolve(&conn, "deepseek-v4.1-flash").expect("resolve");
    match &plan {
        RoutingPlan::Combo {
            combo_id: got,
            combo_name,
            ..
        } => {
            assert_eq!(*got, combo_id, "the combo wins the bare name");
            assert_eq!(combo_name, "deepseek-v4.1-flash");
        }
        other => panic!("expected the combo plan, got {other:?}"),
    }

    // Explicit provider prefix → direct dispatch to that provider's row.
    let plan = resolve(&conn, "openrouter/deepseek-v4.1-flash").expect("resolve");
    match &plan {
        RoutingPlan::Combo { targets, .. } => {
            assert_eq!(
                targets[0].model_row_id,
                Some(model_row),
                "the prefixed provider dispatches directly"
            );
        }
        other => panic!("expected the direct model plan, got {other:?}"),
    }

    let plan = resolve(&conn, "combo:deepseek-v4.1-flash").expect("resolve");
    let RoutingPlan::Combo {
        combo_id: got,
        combo_name,
        ..
    } = plan
    else {
        panic!("expected the named combo via prefix, got {plan:?}");
    };
    assert_eq!(got, combo_id);
    assert_eq!(combo_name, "deepseek-v4.1-flash");

    // The operator contract: a bare name with NO combo must fail even
    // when live model rows carry that model_id. Never guess a provider.
    conn.execute(
        "DELETE FROM combos WHERE id = ?1",
        rusqlite::params![combo_id.0],
    )
    .expect("delete combo");
    let plan = resolve(&conn, "deepseek-v4.1-flash").expect("resolve");
    let RoutingPlan::NotFound { model, .. } = plan else {
        panic!("bare name without combo must fail even with live model rows, got {plan:?}");
    };
    assert_eq!(model, "deepseek-v4.1-flash");
}

#[test]
fn resolve_not_found() {
    let (pool, _path) = fresh_pool();
    let conn = pool.writer();
    seed_provider(&conn, "openrouter");
    seed_model(&conn, "openrouter", "real-model");
    let plan = resolve(&conn, "ghost").expect("resolve");
    let RoutingPlan::NotFound { model, hint } = plan else {
        panic!("expected NotFound, got {plan:?}");
    };
    assert_eq!(model, "ghost");
    assert!(hint.is_none(), "no combo: prefix → no hint");
}

#[test]
fn resolve_inactive_provider_returns_not_found() {
    let (pool, _path) = fresh_pool();
    let conn = pool.writer();
    seed_provider(&conn, "openrouter");
    seed_healthy_account(&conn, "openrouter");
    seed_model(&conn, "openrouter", "anthropic/claude-3.5");
    // the model row is still active, the provider gate is what fails
    providers::set_active(&conn, &ProviderId::new("openrouter"), false).expect("deactivate");

    let plan = resolve(&conn, "anthropic/claude-3.5").expect("resolve");
    let RoutingPlan::NotFound { .. } = plan else {
        panic!("expected NotFound for inactive provider, got {plan:?}");
    };
}

#[test]
fn resolve_unhealthy_account_returns_direct_with_none() {
    let (pool, _path) = fresh_pool();
    let conn = pool.writer();
    seed_provider(&conn, "openrouter");
    // no healthy account: the plan still resolves, rotation happens at
    // request time
    seed_model(&conn, "openrouter", "anthropic/claude-3.5");

    // Direct dispatch needs the explicit provider prefix.
    let plan = resolve(&conn, "openrouter/anthropic/claude-3.5").expect("resolve");
    let RoutingPlan::Combo { targets, .. } = plan else {
        panic!("expected Combo, got {plan:?}");
    };
    assert!(
        targets[0].account_id.is_none(),
        "no healthy account → account_id is None for auto-rotation"
    );
}

#[test]
fn resolve_strips_known_provider_prefix() {
    let (pool, _path) = fresh_pool();
    let conn = pool.writer();
    seed_provider(&conn, "openrouter");
    seed_healthy_account(&conn, "openrouter");
    // upstream ids may carry their own `/`: "openrouter/foo/bar" must
    // resolve to model_id "foo/bar"
    seed_model(&conn, "openrouter", "foo/bar");

    let plan = resolve(&conn, "openrouter/foo/bar").expect("resolve");
    let RoutingPlan::Combo { .. } = plan else {
        panic!("expected Combo, got {plan:?}");
    };
}

#[test]
fn resolve_does_not_strip_unknown_provider_prefix() {
    let (pool, _path) = fresh_pool();
    let conn = pool.writer();
    seed_provider(&conn, "openrouter");
    seed_healthy_account(&conn, "openrouter");
    // no provider named "anthropic": `anthropic/` stays part of the
    // model id. The bare `anthropic/claude-3.5` string has no combo with
    // that name, so under the bare-name policy it must fail even though
    // a live model row carries that full id.
    seed_model(&conn, "openrouter", "anthropic/claude-3.5");

    let plan = resolve(&conn, "anthropic/claude-3.5").expect("resolve");
    let RoutingPlan::NotFound { .. } = plan else {
        panic!("bare name without combo must fail, got {plan:?}");
    };

    // The same id through the known provider prefix dispatches directly.
    let plan = resolve(&conn, "openrouter/anthropic/claude-3.5").expect("resolve");
    let RoutingPlan::Combo { .. } = plan else {
        panic!("expected Combo, got {plan:?}");
    };
}

#[test]
fn build_synthetic_combo_is_well_formed() {
    let (combo, targets) = build_synthetic_combo(
        ProviderId::new("openrouter"),
        Some(AccountId(42)),
        ModelRowId(7),
        crate::providers::RateLimitScope::Account,
    );
    assert_eq!(combo.id, ComboId(SYNTHETIC_COMBO_ID));
    assert_eq!(combo.name, SYNTHETIC_COMBO_NAME);
    assert_eq!(combo.race_size, 1);
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].provider_id, ProviderId::new("openrouter"));
    assert_eq!(targets[0].account_id, Some(AccountId(42)));
    assert_eq!(targets[0].model_row_id, Some(ModelRowId(7)));
}

#[test]
fn resolve_with_options_pins_provider_and_account() {
    let (pool, _path) = fresh_pool();
    let conn = pool.writer();
    seed_provider(&conn, "justwoker");
    let account_id = seed_healthy_account(&conn, "justwoker");
    let model_row = seed_model(&conn, "justwoker", "claude-opus-4-8");

    let plan = resolve_with_options(
        &conn,
        "claude-opus-4-8",
        Some("justwoker"),
        Some(account_id),
    )
    .expect("resolve_with_options");

    let RoutingPlan::Combo { targets, .. } = plan else {
        panic!("expected Combo, got {plan:?}");
    };
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].provider_id, ProviderId::new("justwoker"));
    assert_eq!(targets[0].model_row_id, Some(model_row));
    assert_eq!(targets[0].account_id, Some(account_id));
}
