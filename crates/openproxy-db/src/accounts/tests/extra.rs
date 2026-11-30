use super::*;

#[test]
fn store_oauth_tokens_without_expiry_keeps_expires_at_null() {
    let conn = open_in_memory();
    seed_antigravity_provider(&conn);
    let master = MasterKey::generate().unwrap();
    let id = create(
        &conn,
        &openproxy_types::ProviderId::new("antigravity"),
        None,
        &master,
        Some("undated"),
        0,
        None,
    )
    .unwrap();

    store_oauth_tokens(
        &conn,
        id,
        &master,
        openproxy_types::accounts::StoreOAuthTokensParams {
            access_token: "permanent-session-token",
            refresh_token: None,
            token_type: "Bearer",
            expires_at: None,
            scope: None,
            provider_specific: None,
            email: None,
        },
    )
    .unwrap();

    let stored: Option<String> = conn
        .query_row(
            "SELECT expires_at FROM accounts WHERE id = ?1",
            [id.0],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        stored.is_none(),
        "an unknown deadline must persist NULL, not a fabricated expiry"
    );
}

// ===== quota_pools persistence (migration 000089) =====

use openproxy_types::AccountId;
use openproxy_types::quota::{
    AccountQuota, QuotaPool, QuotaPoolStatus, QuotaSource, zai_remaining_fraction,
};

const NOW: u64 = 1_700_000_000;

fn zai_account() -> (rusqlite::Connection, crate::secrets::MasterKey, AccountId) {
    let conn = open_in_memory();
    seed_antigravity_provider(&conn);
    let master = MasterKey::generate().unwrap();
    let id = create(
        &conn,
        &openproxy_types::ProviderId::new("antigravity"),
        None,
        &master,
        Some("zai-account"),
        10,
        None,
    )
    .unwrap();
    (conn, master, id)
}

fn starter_pool(remaining: Option<i64>, status: QuotaPoolStatus) -> QuotaPool {
    QuotaPool {
        id: "starter-glm".into(),
        source: QuotaSource::ZcodeStarter,
        plan_name: Some("ZCode Starter".into()),
        status,
        unit: "requests".into(),
        used: Some(100 - remaining.unwrap_or(0)),
        limit: Some(100),
        remaining,
        reset_at: None,
        expires_at: None,
        starts_at: None,
        model_ids: vec!["glm-4.6".into()],
        model_details: None,
        fetch_error: None,
        last_fetched_at: "1700000000".into(),
    }
}

fn coding_pool(remaining: Option<i64>, status: QuotaPoolStatus) -> QuotaPool {
    QuotaPool {
        id: "coding-plan".into(),
        source: QuotaSource::CodingPlan,
        plan_name: Some("Coding Plan Pro".into()),
        status,
        unit: "requests".into(),
        used: Some(1000 - remaining.unwrap_or(0)),
        limit: Some(1000),
        remaining,
        reset_at: None,
        expires_at: None,
        starts_at: None,
        model_ids: Vec::new(),
        model_details: None,
        fetch_error: None,
        last_fetched_at: "1700000000".into(),
    }
}

#[test]
fn migration_000089_adds_quota_pools_column() {
    let conn = open_in_memory();
    let has: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM pragma_table_info('accounts') WHERE name = 'quota_pools'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(has, 1, "accounts.quota_pools must exist");

    let versions: Vec<i64> = {
        let mut stmt = conn
            .prepare("SELECT version FROM schema_migrations WHERE version = 89")
            .unwrap();
        let rows = stmt.query_map([], |r| r.get(0)).unwrap();
        rows.map(|r| r.unwrap()).collect()
    };
    assert_eq!(
        versions,
        vec![89],
        "migration 89 must be embedded and applied"
    );
}

#[test]
fn set_quota_roundtrips_both_pools_through_get_and_list() {
    let (conn, master, id) = zai_account();
    let pools: Vec<QuotaPool> = vec![
        starter_pool(Some(40), QuotaPoolStatus::Active),
        coding_pool(Some(250), QuotaPoolStatus::Active),
    ];
    let q = AccountQuota {
        session_used: Some(7),
        session_limit: Some(100),
        pools: Some(pools.into_boxed_slice()),
        ..AccountQuota::empty()
    };
    set_quota(&conn, id, &q).unwrap();

    // get(): projection index 24 must land in quota_pools.
    let acc = get(&conn, id, &master).unwrap().unwrap();
    let stored = acc.quota_pools.as_deref().expect("pools present after get");
    assert_eq!(stored.len(), 2);
    assert_eq!(stored[0].source, QuotaSource::ZcodeStarter);
    assert_eq!(stored[0].remaining, Some(40));
    assert_eq!(stored[1].source, QuotaSource::CodingPlan);
    assert_eq!(stored[1].limit, Some(1000));
    // Legacy aggregate columns untouched.
    assert_eq!(acc.quota_session_used, Some(7));

    // list(): same projection, so the mapper index must not have drifted.
    let listed = list(&conn, None, &master).unwrap();
    let listed = listed
        .into_iter()
        .find(|a| a.id == id)
        .expect("account in list");
    assert_eq!(listed.quota_pools, acc.quota_pools);

    // The two pools stay independent: the starter's half-consumed bucket does
    // not pull the coding plan's 0.25 down to 0.2.
    let frac = zai_remaining_fraction(stored, "glm-4.6", NOW);
    assert!((frac.unwrap() - 0.4).abs() < 1e-9, "got {frac:?}");

    // And the starter is authoritative for its model only.
    let other = zai_remaining_fraction(stored, "other-model", NOW);
    assert!((other.unwrap() - 0.25).abs() < 1e-9, "got {other:?}");
}

#[test]
fn account_without_pools_deserializes_as_none() {
    let (conn, master, id) = zai_account();
    let q = AccountQuota {
        session_used: Some(3),
        session_limit: Some(10),
        ..AccountQuota::empty()
    };
    set_quota(&conn, id, &q).unwrap();

    let acc = get(&conn, id, &master).unwrap().unwrap();
    assert!(
        acc.quota_pools.is_none(),
        "legacy row must read pools = None"
    );

    // A pre-000089 row (column added by ALTER, therefore NULL) is the same case:
    // serialize the account and confirm `quota_pools` is skipped, not emitted.
    let json = serde_json::to_string(&acc).unwrap();
    assert!(!json.contains("quota_pools"), "must skip None: {json}");
}

#[test]
fn exhausted_starter_does_not_retire_the_coding_plan() {
    let (conn, master, id) = zai_account();
    let pools: Vec<QuotaPool> = vec![
        starter_pool(Some(0), QuotaPoolStatus::Exhausted),
        coding_pool(Some(500), QuotaPoolStatus::Active),
    ];
    let q = AccountQuota {
        pools: Some(pools.into_boxed_slice()),
        ..AccountQuota::empty()
    };
    set_quota(&conn, id, &q).unwrap();

    let acc = get(&conn, id, &master).unwrap().unwrap();
    let stored = acc.quota_pools.as_deref().unwrap();
    let frac = zai_remaining_fraction(stored, "glm-4.6", NOW);
    assert!((frac.unwrap() - 0.5).abs() < 1e-9, "got {frac:?}");
}

#[test]
fn unreadable_source_stays_unknown_not_zero() {
    let (conn, master, id) = zai_account();
    let mut unreadable = coding_pool(None, QuotaPoolStatus::Unavailable);
    unreadable.fetch_error = Some("upstream 500".into());
    let q = AccountQuota {
        pools: Some(vec![unreadable].into_boxed_slice()),
        ..AccountQuota::empty()
    };
    set_quota(&conn, id, &q).unwrap();

    let acc = get(&conn, id, &master).unwrap().unwrap();
    let stored = acc.quota_pools.as_deref().unwrap();
    assert_eq!(
        zai_remaining_fraction(stored, "glm-4.6", NOW),
        None,
        "a fetch failure is unknown, not exhausted"
    );
}

#[test]
fn empty_pools_are_stored_as_null() {
    let (conn, master, id) = zai_account();
    let q = AccountQuota {
        pools: Some(Vec::new().into_boxed_slice()),
        ..AccountQuota::empty()
    };
    set_quota(&conn, id, &q).unwrap();

    let raw: Option<String> = conn
        .query_row(
            "SELECT quota_pools FROM accounts WHERE id = ?1",
            rusqlite::params![id.0],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(raw, None, "empty payload collapses to NULL on disk");
    let acc = get(&conn, id, &master).unwrap().unwrap();
    assert!(acc.quota_pools.is_none());
}

#[test]
fn set_quota_clears_pools_without_touching_other_accounts() {
    let (conn, master, id_a) = zai_account();
    let id_b = create(
        &conn,
        &openproxy_types::ProviderId::new("antigravity"),
        None,
        &master,
        Some("other"),
        20,
        None,
    )
    .unwrap();

    let q = AccountQuota {
        pools: Some(vec![starter_pool(Some(50), QuotaPoolStatus::Active)].into_boxed_slice()),
        ..AccountQuota::empty()
    };
    set_quota(&conn, id_a, &q).unwrap();

    // Explicit empty pool snapshot clears A only; missing pools is legacy data.
    set_quota(
        &conn,
        id_a,
        &AccountQuota {
            pools: Some(Vec::new().into_boxed_slice()),
            ..AccountQuota::empty()
        },
    )
    .unwrap();
    let a = get(&conn, id_a, &master).unwrap().unwrap();
    assert!(a.quota_pools.is_none());
    let b = get(&conn, id_b, &master).unwrap().unwrap();
    assert!(b.quota_pools.is_none());

    // Unknown account still reports not-found rather than silently succeeding.
    let err = set_quota(&conn, AccountId(9_999_999), &AccountQuota::empty()).unwrap_err();
    assert!(matches!(
        err,
        openproxy_types::CoreError::AccountNotFound(_)
    ));
}

#[test]
fn next_priority_appends_after_existing_accounts() {
    let master = MasterKey::generate().unwrap();
    let conn = open_in_memory();
    seed_antigravity_provider(&conn);
    let provider = ProviderId::new("antigravity");

    // Sin cuentas, la primera toma el paso base.
    assert_eq!(next_priority_for_provider(&conn, &provider).unwrap(), 10);

    let a = create(&conn, &provider, Some("sk-1"), &master, Some("a"), 10, None).unwrap();
    assert_eq!(next_priority_for_provider(&conn, &provider).unwrap(), 20);

    let b = create(&conn, &provider, Some("sk-2"), &master, Some("b"), 20, None).unwrap();
    assert_eq!(next_priority_for_provider(&conn, &provider).unwrap(), 30);

    // Prioridades manuales fuera de la rejilla no rompen el cálculo.
    create(
        &conn,
        &provider,
        Some("sk-3"),
        &master,
        Some("c"),
        137,
        None,
    )
    .unwrap();
    assert_eq!(next_priority_for_provider(&conn, &provider).unwrap(), 147);

    let _ = (a, b);
}

#[test]
fn reorder_accounts_rewrites_priorities_from_submitted_order() {
    let master = MasterKey::generate().unwrap();
    let conn = open_in_memory();
    seed_antigravity_provider(&conn);
    let provider = ProviderId::new("antigravity");

    let a = create(&conn, &provider, Some("sk-1"), &master, Some("a"), 10, None).unwrap();
    let b = create(&conn, &provider, Some("sk-2"), &master, Some("b"), 20, None).unwrap();
    let c = create(&conn, &provider, Some("sk-3"), &master, Some("c"), 30, None).unwrap();

    reorder_accounts(&conn, &provider, &[c, a, b]).unwrap();

    let priority_of = |id: AccountId| -> i32 {
        conn.query_row(
            "SELECT priority FROM accounts WHERE id = ?1",
            params![id.0],
            |r| r.get(0),
        )
        .unwrap()
    };
    assert_eq!(priority_of(c), 10);
    assert_eq!(priority_of(a), 20);
    assert_eq!(priority_of(b), 30);

    // El orden de lectura sigue la nueva prioridad.
    let order: Vec<i64> = list(&conn, Some(&provider), &master)
        .unwrap()
        .into_iter()
        .map(|x| x.id.0)
        .collect();
    assert_eq!(order, vec![c.0, a.0, b.0]);
}

#[test]
fn reorder_accounts_rejects_partial_foreign_and_duplicate_ids() {
    let master = MasterKey::generate().unwrap();
    let conn = open_in_memory();
    seed_antigravity_provider(&conn);
    let provider = ProviderId::new("antigravity");
    conn.execute(
        "INSERT INTO providers (id, name, base_url, auth_type, format) \
         VALUES ('other', 'Other', 'https://example.org', 'bearer', 'openai')",
        [],
    )
    .unwrap();
    let other = ProviderId::new("other");

    let a = create(&conn, &provider, Some("sk-1"), &master, Some("a"), 10, None).unwrap();
    let b = create(&conn, &provider, Some("sk-2"), &master, Some("b"), 20, None).unwrap();
    let foreign = create(&conn, &other, Some("sk-9"), &master, Some("x"), 10, None).unwrap();

    // Lista parcial: no cubre todas las cuentas del proveedor.
    assert!(reorder_accounts(&conn, &provider, &[a]).is_err());
    // Id de otro proveedor.
    assert!(reorder_accounts(&conn, &provider, &[a, b, foreign]).is_err());
    // Duplicado.
    assert!(reorder_accounts(&conn, &provider, &[a, a, b]).is_err());

    // Ningún rechazo toca las prioridades existentes.
    let priority_of = |id: AccountId| -> i32 {
        conn.query_row(
            "SELECT priority FROM accounts WHERE id = ?1",
            params![id.0],
            |r| r.get(0),
        )
        .unwrap()
    };
    assert_eq!(priority_of(a), 10);
    assert_eq!(priority_of(b), 20);
    assert_eq!(priority_of(foreign), 10);
}

#[test]
fn clearing_an_unset_rate_limit_writes_nothing() {
    let (conn, _key, id) = zai_account();
    let changes_before = conn.total_changes();
    assert!(!clear_rate_limited_until(&conn, id).unwrap());
    assert_eq!(
        conn.total_changes(),
        changes_before,
        "no row may be rewritten"
    );

    set_rate_limited_until(&conn, id, Some("2999-01-01T00:00:00Z")).unwrap();
    assert!(clear_rate_limited_until(&conn, id).unwrap());
    let until: Option<String> = conn
        .query_row(
            "SELECT rate_limited_until FROM accounts WHERE id = ?1",
            [id.0],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(until, None);
}

#[test]
fn test_account_set_active_and_oauth_retention() {
    let conn = open_in_memory();
    seed_antigravity_provider(&conn);
    let master = MasterKey::generate().unwrap();

    let provider = openproxy_types::ProviderId::new("antigravity");
    let acc_id = create(
        &conn,
        &provider,
        Some("sk-test-secret-key"),
        &master,
        Some("active-test"),
        10,
        None,
    )
    .unwrap();

    let acc = get(&conn, acc_id, &master).unwrap().unwrap();
    assert!(acc.active, "accounts should default to active = true");

    store_oauth_tokens(
        &conn,
        acc_id,
        &master,
        openproxy_types::accounts::StoreOAuthTokensParams {
            access_token: "test-token",
            refresh_token: Some("refresh-token"),
            token_type: "Bearer",
            expires_at: Some("2026-12-01T00:00:00Z"),
            scope: None,
            provider_specific: None,
            email: Some("dev@example.com"),
        },
    )
    .unwrap();

    // Pause / deactivate the account
    set_active(&conn, acc_id, false).unwrap();
    let acc_paused = get(&conn, acc_id, &master).unwrap().unwrap();
    assert!(
        !acc_paused.active,
        "account should now be paused (active = false)"
    );

    // Ensure it is STILL picked up by OAuth expiry checks so token refresh continues
    let expiring = list_expiring_oauth_accounts(&conn, 86400 * 365, &master).unwrap();
    assert_eq!(expiring.len(), 1);
    assert_eq!(expiring[0].id, acc_id);
    assert!(!expiring[0].active);

    // Re-activate
    set_active(&conn, acc_id, true).unwrap();
    let acc_active = get(&conn, acc_id, &master).unwrap().unwrap();
    assert!(acc_active.active);
}
