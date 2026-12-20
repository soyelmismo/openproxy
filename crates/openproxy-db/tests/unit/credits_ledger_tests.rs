//! Upgrade and FIFO regressions against isolated in-memory SQLite only.
use rusqlite::Connection;

fn db() -> Connection {
    crate::testing::open_in_memory()
}

#[test]
fn finite_lots_are_spent_before_nonexpiring_lots() {
    let conn = db();
    conn.execute_batch("INSERT INTO credit_transactions(api_key_id,kind,amount_units,remaining_units,expires_at) VALUES
        (1,'grant',100,100,NULL), (1,'grant',100,100,datetime('now','+1 day'));").unwrap();
    crate::credits_ledger::record_spend(&conn, 1, 75).unwrap();
    let left: Vec<i64> = conn
        .prepare("SELECT remaining_units FROM credit_transactions ORDER BY id")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(left, vec![100, 25]);
}

#[test]
fn nonfunding_rows_cannot_fabricate_spendable_balance() {
    let conn = db();
    conn.execute_batch("INSERT INTO credit_transactions(api_key_id,kind,amount_units,remaining_units) VALUES(1,'spend',100,100)").unwrap();
    assert_eq!(crate::credits_ledger::balance_units(&conn, 1).unwrap(), 0);
}

#[test]
fn checkout_migration_links_historical_mints_and_prevents_usage_recharge() {
    let mut conn = Connection::open_in_memory().unwrap();
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    let mut paths: Vec<_> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| {
            p.extension().is_some_and(|x| x == "sql")
                && p.file_name().unwrap().to_string_lossy().starts_with("000")
                && p.file_name().unwrap().to_string_lossy().as_ref() < "000121"
        })
        .collect();
    paths.sort();
    conn.execute_batch("PRAGMA foreign_keys=OFF; CREATE TABLE schema_migrations(version INTEGER PRIMARY KEY,applied_at TEXT NOT NULL DEFAULT(datetime('now')))").unwrap();
    for path in paths {
        conn.execute_batch(&std::fs::read_to_string(&path).unwrap())
            .unwrap();
        let version: i64 = path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .split('_')
            .next()
            .unwrap()
            .parse()
            .unwrap();
        conn.execute(
            "INSERT INTO schema_migrations(version) VALUES(?1)",
            [version],
        )
        .unwrap();
    }
    conn.execute_batch("INSERT INTO credit_orders(order_code,amount_units,base_units,ttl_days,status,expires_at) VALUES('OP-UPGRADE',5000000,5000000,7,'minted',datetime('now'));
        INSERT INTO credit_transactions(api_key_id,order_id,kind,amount_units,remaining_units) VALUES(42,1,'topup',5000000,5000000);
        INSERT INTO usage(request_id,trace_id,provider_id,upstream_model_id,attempt,race_total,race_lost,total_ms,status_code,client_response) VALUES('migration-usage','fixture','fixture','fixture',1,1,0,1,200,1)").unwrap();
    crate::migrations::run(&mut conn).unwrap();
    assert_eq!(
        conn.query_row("SELECT api_key_id FROM credit_orders", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        42
    );
    assert_eq!(
        conn.query_row("SELECT credits_debited FROM usage", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        1
    );
    crate::migrations::run(&mut conn).unwrap();
    assert!(
        crate::credits_ledger::reconcile(&conn)
            .unwrap()
            .is_consistent()
    );
}

#[test]
fn nested_transaction_rolls_back_partial_lot_updates_via_savepoint() {
    let mut conn = db();
    conn.execute_batch(
        "INSERT INTO credit_transactions(id, api_key_id, kind, amount_units, remaining_units, expires_at) VALUES
            (1, 1, 'grant', 50, 50, datetime('now', '+1 day')),
            (2, 1, 'grant', 50, 50, datetime('now', '+2 days'));
         CREATE TRIGGER fail_second_lot BEFORE UPDATE ON credit_transactions
         WHEN NEW.id = 2
         BEGIN
             SELECT RAISE(ABORT, 'injected second-lot failure');
         END;",
    )
    .unwrap();

    // Caller owns an outer transaction and commits even if `record_spend` fails
    // (mirroring recovery paths that catch spend errors).
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    crate::credits_ledger::set_last_scanned_block(&tx, 777).unwrap();

    // Attempting to spend 75 updates lot 1 (50 -> 0) and fails on lot 2.
    assert!(crate::credits_ledger::record_spend(&tx, 1, 75).is_err());
    tx.commit().unwrap();

    // The savepoint rolled back lot 1's partial decrement while preserving the
    // outer transaction's own write.
    let lots: Vec<(i64, String)> = conn
        .prepare("SELECT remaining_units, status FROM credit_transactions ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(
        lots,
        vec![(50, "active".to_string()), (50, "active".to_string())]
    );
    assert_eq!(
        crate::credits_ledger::last_scanned_block(&conn).unwrap(),
        777
    );
}

#[test]
fn record_spend_saturates_large_lot_sum_without_overflow() {
    let conn = db();
    let half = i64::MAX - 10;
    conn.execute_batch(&format!(
        "INSERT INTO credit_transactions(api_key_id, kind, amount_units, remaining_units) VALUES
            (1, 'grant', {half}, {half}),
            (1, 'grant', {half}, {half});"
    ))
    .unwrap();
    let spent = crate::credits_ledger::record_spend(&conn, 1, 25).unwrap();
    assert_eq!(spent, 25);
    let first_remaining: i64 = conn
        .query_row(
            "SELECT remaining_units FROM credit_transactions ORDER BY id LIMIT 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(first_remaining, i64::MAX - 35);
}

#[test]
fn expired_lots_are_excluded_and_last_draw_caps_at_live_balance() {
    let conn = db();
    // Seed one expired lot (500 units in the past) and two active lots (30 + 40 = 70 units).
    conn.execute_batch(
        "INSERT INTO credit_transactions(api_key_id, kind, amount_units, remaining_units, expires_at) VALUES
            (1, 'grant', 500, 500, '2020-01-01 00:00:00'),
            (1, 'grant', 30, 30, '2099-01-01 00:00:00'),
            (1, 'grant', 40, 40, NULL);",
    )
    .unwrap();

    // Balance must ignore the expired 500-unit lot.
    assert_eq!(crate::credits_ledger::balance_units(&conn, 1).unwrap(), 70);

    // A spend of 50 drains the finite live lot (30) + 20 from the non-expiring lot,
    // never touching the expired 500-unit lot.
    assert_eq!(
        crate::credits_ledger::record_spend(&conn, 1, 50).unwrap(),
        50
    );
    assert_eq!(crate::credits_ledger::balance_units(&conn, 1).unwrap(), 20);

    // Under LAST-DRAW semantics, spending 80 (> 20 remaining live, even though 520 raw)
    // charges only the live remainder (20) and leaves the expired 500-unit lot untouched.
    assert_eq!(
        crate::credits_ledger::record_spend(&conn, 1, 80).unwrap(),
        20
    );
    assert_eq!(crate::credits_ledger::balance_units(&conn, 1).unwrap(), 0);

    let lots: Vec<(i64, String)> = conn
        .prepare("SELECT remaining_units, status FROM credit_transactions WHERE kind = 'grant' ORDER BY id")
        .unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(
        lots,
        vec![
            (500, "active".to_string()),
            (0, "exhausted".to_string()),
            (0, "exhausted".to_string()),
        ],
        "expired lot must remain untouched while active lots exhaust to zero"
    );
}

#[test]
fn record_spend_accounts_for_negative_clawback_lots() {
    let conn = db();
    // +100 topup and -80 negative adjust (clawback) => net balance is +20.
    conn.execute(
        "INSERT INTO credit_transactions (api_key_id, kind, amount_units, remaining_units, status) \
         VALUES (1, 'topup', 100, 100, 'active')",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO credit_transactions (api_key_id, kind, amount_units, remaining_units, status) \
         VALUES (1, 'adjust', -80, -80, 'active')",
        [],
    )
    .unwrap();
    assert_eq!(crate::credits_ledger::balance_units(&conn, 1).unwrap(), 20);

    // Attempting to spend 50 must clamp to the net positive balance (20), not 50.
    let charged = crate::credits_ledger::record_spend(&conn, 1, 50).unwrap();
    assert_eq!(charged, 20);
    assert_eq!(crate::credits_ledger::balance_units(&conn, 1).unwrap(), 0);

    // Further spend with 0 net balance charges nothing even though the positive lot still has 80.
    assert_eq!(
        crate::credits_ledger::record_spend(&conn, 1, 10).unwrap(),
        0
    );
}

#[test]
fn payg_balance_and_overflow_flag_and_fefo_consumption() {
    let conn = crate::testing::open_in_memory();
    conn.execute(
        "INSERT INTO api_keys (key_hash, label) VALUES ('hash_payg_157', 'hybrid-key')",
        [],
    )
    .unwrap();
    let key_id = conn.last_insert_rowid();

    assert!(!crate::credits_ledger::payg_overflow_enabled(&conn, key_id).unwrap());
    assert!(crate::credits_ledger::set_payg_overflow_enabled(&conn, key_id, true).unwrap());
    assert!(crate::credits_ledger::payg_overflow_enabled(&conn, key_id).unwrap());
    assert!(!crate::credits_ledger::set_payg_overflow_enabled(&conn, 999_999, true).unwrap());

    // Insert one expiring plan lot ($5.00) and one non-expiring PAYG lot ($10.00).
    conn.execute(
        "INSERT INTO credit_transactions (api_key_id, kind, amount_units, remaining_units, status, expires_at)          VALUES (?1, 'grant', 5000000, 5000000, 'active', datetime('now', '+30 days'))",
        [key_id],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO credit_transactions (api_key_id, kind, amount_units, remaining_units, status, expires_at)          VALUES (?1, 'topup', 10000000, 10000000, 'active', NULL)",
        [key_id],
    )
    .unwrap();

    assert_eq!(crate::credits_ledger::balance_units(&conn, key_id).unwrap(), 15_000_000);
    assert_eq!(crate::credits_ledger::payg_balance_units(&conn, key_id).unwrap(), 10_000_000);

    // Spending $6.00 consumes the $5.00 expiring lot first, then $1.00 from PAYG.
    let spent = crate::credits_ledger::record_spend(&conn, key_id, 6_000_000).unwrap();
    assert_eq!(spent, 6_000_000);
    assert_eq!(crate::credits_ledger::balance_units(&conn, key_id).unwrap(), 9_000_000);
    assert_eq!(crate::credits_ledger::payg_balance_units(&conn, key_id).unwrap(), 9_000_000);
}

#[test]
fn spendable_balance_in_quota_overflow_excludes_locked_plan_balance() {
    let conn = crate::testing::open_in_memory();
    conn.execute(
        "INSERT INTO credit_tiers (name, price_usd, credit_usd, ttl_days, five_hour_usd_cap, active)          VALUES ('pro', 10.0, 20.0, 30, 1.0, 1)",
        [],
    )
    .unwrap();
    let tier_id = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO api_keys (key_hash, label, tier_id, payg_overflow_enabled)          VALUES ('hash_ovf_cap', 'ovf-cap', ?1, 1)",
        [tier_id],
    )
    .unwrap();
    let key_id = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO api_key_quotas (api_key_id, five_hour_usd_cap, five_hour_started_at)          VALUES (?1, 1.0, datetime('now', '-1 hour'))",
        [key_id],
    )
    .unwrap();
    // $20 active expiring plan lot + $0.05 non-expiring PAYG lot.
    conn.execute(
        "INSERT INTO credit_transactions (api_key_id, kind, amount_units, remaining_units, status, expires_at)          VALUES (?1, 'topup', 20000000, 20000000, 'active', datetime('now', '+20 days'))",
        [key_id],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO credit_transactions (api_key_id, kind, amount_units, remaining_units, status, expires_at)          VALUES (?1, 'topup', 50000, 50000, 'active', NULL)",
        [key_id],
    )
    .unwrap();

    // Before 5h cap is hit, full balance ($20.05) is spendable.
    assert_eq!(
        crate::credits_ledger::spendable_balance_units(&conn, key_id).unwrap(),
        20_050_000
    );

    // Hit the $1.00 5h cap with a plan usage row.
    conn.execute(
        "INSERT INTO usage (request_id, trace_id, provider_id, upstream_model_id, attempt, status_code, total_ms, race_total, race_lost, api_key_id, client_response, cost_usd, billing_source, created_at)          VALUES ('req-cap-1', 'tr-cap-1', 'openai', 'gpt-4o', 1, 200, 100, 1, 0, ?1, 1, 1.0, 'plan', datetime('now', '-5 minutes'))",
        [key_id],
    )
    .unwrap();

    // Now the 5h window is exhausted: spendable_balance_units MUST return ONLY PAYG ($0.05),
    // never counting the $20.00 locked plan balance.
    assert_eq!(
        crate::credits_ledger::spendable_balance_units(&conn, key_id).unwrap(),
        50_000
    );
}

#[test]
fn expired_plan_key_can_spend_payg_topup_even_when_overflow_disabled() {
    let conn = crate::testing::open_in_memory();
    conn.execute(
        "INSERT INTO credit_tiers (name, price_usd, credit_usd, ttl_days, active)          VALUES ('starter-exp', 10.0, 15.0, 30, 1)",
        [],
    )
    .unwrap();
    let tier_id = conn.last_insert_rowid();
    conn.execute(
        "INSERT INTO api_keys (key_hash, label, tier_id, payg_overflow_enabled)          VALUES ('hash_exp_payg', 'exp-payg', ?1, 0)",
        [tier_id],
    )
    .unwrap();
    let key_id = conn.last_insert_rowid();

    // Old plan lot already expired in the past.
    conn.execute(
        "INSERT INTO credit_transactions (api_key_id, kind, amount_units, remaining_units, status, expires_at)          VALUES (?1, 'topup', 15000000, 5000000, 'expired', datetime('now', '-2 days'))",
        [key_id],
    )
    .unwrap();
    // Fresh non-expiring PAYG top-up ($10.00).
    conn.execute(
        "INSERT INTO credit_transactions (api_key_id, kind, amount_units, remaining_units, status, expires_at)          VALUES (?1, 'topup', 10000000, 10000000, 'active', NULL)",
        [key_id],
    )
    .unwrap();

    // Because the plan cycle expired, PAYG is spendable even with payg_overflow_enabled = 0.
    assert_eq!(
        crate::credits_ledger::spendable_balance_units(&conn, key_id).unwrap(),
        10_000_000
    );

    // Bill a $1.00 usage row: it debits PAYG and records billing_source = 'payg'.
    conn.execute(
        "INSERT INTO usage (request_id, trace_id, provider_id, upstream_model_id, attempt, status_code, total_ms, race_total, race_lost, api_key_id, client_response, cost_usd)          VALUES ('req-exp-1', 'tr-exp-1', 'openai', 'gpt-4o', 1, 200, 100, 1, 0, ?1, 1, 1.0)",
        [key_id],
    )
    .unwrap();
    let usage_id = conn.last_insert_rowid();
    let charged = crate::credits_billing::debit_usage(&conn, usage_id).unwrap();
    assert_eq!(charged, Some(1_000_000));
    assert_eq!(
        crate::cost::get_usage_billing_source(&conn, usage_id).unwrap(),
        Some(openproxy_types::BillingSource::Payg)
    );
    assert_eq!(
        crate::credits_ledger::payg_balance_units(&conn, key_id).unwrap(),
        9_000_000
    );
}
