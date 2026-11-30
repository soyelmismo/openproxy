use super::*;
fn db() -> Connection {
    let conn = crate::testing::open_in_memory();
    conn.execute(
        "INSERT INTO api_keys(key_hash) VALUES ('billing-fixture')",
        [],
    )
    .unwrap();
    conn.execute("INSERT INTO credit_transactions(api_key_id,kind,amount_units,remaining_units) VALUES(1,'grant',1000000,1000000)", []).unwrap();
    conn.execute("INSERT INTO usage(request_id,trace_id,provider_id,upstream_model_id,attempt,race_total,race_lost,total_ms,status_code,client_response,cost_usd,api_key_id) VALUES('bill-fixture','fixture','fixture','fixture',1,1,0,1,200,1,0.25,1)", []).unwrap();
    conn
}
fn db_without_ledger() -> Connection {
    let conn = crate::testing::open_in_memory();
    conn.execute(
        "INSERT INTO api_keys(key_hash) VALUES ('billing-no-ledger')",
        [],
    )
    .unwrap();
    // Real-world shape of the row that exposed the gap: a priced 200 with
    // a key that never had a credit_transactions entry.
    conn.execute("INSERT INTO usage(request_id,trace_id,provider_id,upstream_model_id,attempt,race_total,race_lost,total_ms,status_code,client_response,cost_usd,api_key_id) VALUES('bill-no-ledger','fixture','fixture','fixture',1,1,0,1,200,1,0.0146004,1)", []).unwrap();
    conn
}
fn charge_pair(conn: &Connection) -> (i64, Option<i64>, Option<f64>) {
    conn.query_row(
        "SELECT credits_debited, charged_units, cost_usd FROM usage",
        [],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .unwrap()
}
#[test]
fn callback_failure_rolls_back_billable_transition_too() {
    let conn = db();
    conn.execute("UPDATE usage SET client_response=0", [])
        .unwrap();
    conn.execute_batch("CREATE TRIGGER fail_callback BEFORE UPDATE ON credit_transactions BEGIN SELECT RAISE(ABORT, 'injected callback failure'); END").unwrap();
    assert!(crate::cost::mark_client_response(&conn, openproxy_types::ids::UsageId(1)).is_err());
    let pair: (i64, i64) = conn
        .query_row(
            "SELECT client_response,credits_debited FROM usage",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(pair, (0, 0));
}
#[test]
fn debit_and_repeated_callbacks_are_idempotent() {
    let conn = db();
    transaction(&conn, |c| debit_usage(c, 1)).unwrap();
    transaction(&conn, |c| debit_usage(c, 1)).unwrap();
    assert_eq!(
        crate::credits_ledger::balance_units(&conn, 1).unwrap(),
        750000
    );
}
#[test]
fn overrun_drains_balance_instead_of_allowing_infinite_free_requests() {
    let conn = db();
    conn.execute("UPDATE usage SET cost_usd = 2", []).unwrap();
    transaction(&conn, |c| debit_usage(c, 1)).unwrap();
    assert_eq!(crate::credits_ledger::balance_units(&conn, 1).unwrap(), 0);
}
#[test]
fn callbacks_share_one_debit_marker() {
    let conn = db();
    conn.execute("UPDATE usage SET client_response=0, combo_target_id=42", [])
        .unwrap();
    crate::cost::mark_winner_usage_row(
        &conn,
        "bill-fixture",
        1,
        openproxy_types::ids::ComboTargetId(42),
    )
    .unwrap();
    crate::cost::mark_client_response(&conn, openproxy_types::ids::UsageId(1)).unwrap();
    crate::cost::mark_winner_usage_row(
        &conn,
        "bill-fixture",
        1,
        openproxy_types::ids::ComboTargetId(42),
    )
    .unwrap();
    assert_eq!(
        crate::credits_ledger::balance_units(&conn, 1).unwrap(),
        750000
    );
}
#[test]
fn debit_records_the_exact_amount_the_ledger_moved() {
    let conn = db();
    assert_eq!(
        transaction(&conn, |c| debit_usage(c, 1)).unwrap(),
        Some(250_000),
        "0.25 USD is 250000 micro-USD, not the price string"
    );
    assert_eq!(charge_pair(&conn), (1, Some(250_000), Some(0.25)));
    // Idempotent: the second callback returns "no attempt" and leaves the
    // recorded amount exactly as the first one wrote it.
    assert_eq!(transaction(&conn, |c| debit_usage(c, 1)).unwrap(), None);
    assert_eq!(charge_pair(&conn).1, Some(250_000));
    assert_eq!(
        crate::credits_ledger::balance_units(&conn, 1).unwrap(),
        750_000
    );
}
#[test]
fn overrun_records_the_clamped_amount_not_the_price() {
    let conn = db();
    conn.execute("UPDATE usage SET cost_usd = 2", []).unwrap();
    assert_eq!(
        transaction(&conn, |c| debit_usage(c, 1)).unwrap(),
        Some(1_000_000),
        "the ledger only moved the remaining balance"
    );
    let (marker, charged, cost) = charge_pair(&conn);
    assert_eq!(marker, 1);
    assert_eq!(charged, Some(1_000_000));
    assert_eq!(cost, Some(2.0), "the calculated price is never rewritten");
}
#[test]
fn key_without_prepaid_credits_records_zero_instead_of_the_price() {
    let conn = db_without_ledger();
    // This is the row shape the dashboard used to mislabel: the marker said
    // "debited" and only the (non-existent) amount could tell the truth.
    assert_eq!(transaction(&conn, |c| debit_usage(c, 1)).unwrap(), Some(0));
    let (marker, charged, cost) = charge_pair(&conn);
    assert_eq!(marker, 1, "the debit path did run");
    assert_eq!(charged, Some(0), "nothing was charged");
    assert!(
        cost.unwrap() > 0.0,
        "cost_usd still carries the calculated price"
    );
    assert_eq!(
        crate::credits_ledger::balance_units(&conn, 1).unwrap(),
        0,
        "no ledger rows were created"
    );
}
#[test]
fn unbillable_row_records_no_attempt_and_no_amount() {
    let conn = db();
    conn.execute("UPDATE usage SET client_response = 0", [])
        .unwrap();
    assert_eq!(transaction(&conn, |c| debit_usage(c, 1)).unwrap(), None);
    assert_eq!(charge_pair(&conn), (0, None, Some(0.25)));
    assert_eq!(
        crate::credits_ledger::balance_units(&conn, 1).unwrap(),
        1_000_000
    );
}
#[test]
fn failed_debit_rolls_back_marker_and_can_retry() {
    let conn = db();
    conn.execute_batch("CREATE TRIGGER fail_debit BEFORE UPDATE ON credit_transactions BEGIN SELECT RAISE(ABORT, 'injected debit failure'); END").unwrap();
    assert!(transaction(&conn, |c| debit_usage(c, 1)).is_err());
    assert_eq!(
        conn.query_row("SELECT credits_debited FROM usage", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    assert_eq!(
        charge_pair(&conn).1,
        None,
        "a rolled-back debit leaves no amount behind"
    );
    conn.execute_batch("DROP TRIGGER fail_debit").unwrap();
    transaction(&conn, |c| debit_usage(c, 1)).unwrap();
    assert_eq!(
        crate::credits_ledger::balance_units(&conn, 1).unwrap(),
        750000
    );
}

#[test]
fn sub_micro_usd_cost_rounds_up_to_one_micro_unit() {
    let conn = db();
    conn.execute("UPDATE usage SET cost_usd = 0.0000001", [])
        .unwrap();
    assert_eq!(
        transaction(&conn, |c| debit_usage(c, 1)).unwrap(),
        Some(1),
        "positive sub-0.5-micro-USD cost must charge at least 1 micro-USD"
    );
    let (marker, charged, _) = charge_pair(&conn);
    assert_eq!(marker, 1);
    assert_eq!(charged, Some(1));
    assert_eq!(
        crate::credits_ledger::balance_units(&conn, 1).unwrap(),
        999_999
    );
}

#[test]
fn usd_to_micro_units_ceil_handles_edge_cases() {
    assert_eq!(usd_to_micro_units_ceil(0.0), 0);
    assert_eq!(usd_to_micro_units_ceil(-0.25), 0);
    assert_eq!(usd_to_micro_units_ceil(f64::NAN), 0);
    assert_eq!(usd_to_micro_units_ceil(f64::INFINITY), 0);
    assert_eq!(usd_to_micro_units_ceil(f64::NEG_INFINITY), 0);
    assert_eq!(usd_to_micro_units_ceil(1e-9), 1);
    assert_eq!(usd_to_micro_units_ceil(0.000_000_49), 1);
    assert_eq!(usd_to_micro_units_ceil(0.000_001), 1);
    assert_eq!(usd_to_micro_units_ceil(0.000_001_1), 2);
    assert_eq!(usd_to_micro_units_ceil(0.25), 250_000);
    assert_eq!(usd_to_micro_units_ceil(1e20), i64::MAX);
}
