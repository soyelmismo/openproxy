use super::*;

fn db() -> Connection {
    let conn = crate::testing::open_in_memory();
    conn.execute(
        "INSERT INTO api_keys(key_hash) VALUES ('reservation-fixture')",
        [],
    )
    .unwrap();
    conn
}

#[test]
fn hold_is_idempotent_and_close_is_once_only() {
    let conn = db();
    let first = hold(&conn, 1, "req-1", 1, 500, false).unwrap();
    let again = hold(&conn, 1, "req-1", 1, 400, true).unwrap();
    assert_eq!(first, again, "re-admission reuses the intent row");
    let held = open(&conn, 1).unwrap();
    assert_eq!(held.len(), 1);
    assert_eq!(
        held[0].reserved_units, 400,
        "an open intent may refresh its budget"
    );

    assert!(close(&conn, first, STATE_SETTLED, OUTCOME_BILLED, 400, "test").unwrap());
    assert!(
        !close(&conn, first, STATE_SETTLED, OUTCOME_BILLED, 400, "test").unwrap(),
        "a closed intent cannot be accounted twice"
    );
    assert!(open(&conn, 1).unwrap().is_empty());
    assert_eq!(reserved_units(&conn, 1).unwrap(), 0);

    // A retry of a finished request never re-arms its evidence.
    assert_eq!(hold(&conn, 1, "req-1", 1, 900, true).unwrap(), first);
    assert!(
        open(&conn, 1).unwrap().is_empty(),
        "a closed intent must stay closed"
    );
    let state: String = conn
        .query_row(
            "SELECT state FROM credit_reservations WHERE id = ?1",
            [first],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(state, "settled");
}

#[test]
fn an_intent_cannot_be_adopted_by_another_key() {
    let conn = db();
    hold(&conn, 1, "req-tenant", 1, 500, false).unwrap();
    let error = hold(&conn, 2, "req-tenant", 1, 500, false).expect_err("cross-tenant hold");
    assert!(error.to_string().contains("belongs to key 1"), "{error}");
    let owner: i64 = conn
        .query_row(
            "SELECT api_key_id FROM credit_reservations WHERE request_id = 'req-tenant'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(owner, 1, "ownership is immutable");
}

#[test]
fn checkpoints_are_monotonic_and_imply_delivery() {
    let conn = db();
    hold(&conn, 1, "req-ckpt", 1, 900, true).unwrap();
    assert!(checkpoint(&conn, 1, "req-ckpt", 1, 300).unwrap());
    assert!(
        checkpoint(&conn, 1, "req-ckpt", 1, 120).unwrap(),
        "a lower report still matches"
    );
    let held = open(&conn, 1).unwrap();
    assert_eq!(
        held[0].generated_units, 300,
        "a later lower checkpoint cannot shrink recorded output"
    );
    assert!(held[0].delivery_started);
    assert_eq!(
        held[0].reserved_units, 900,
        "the admitted budget is never overwritten by a checkpoint"
    );

    close(
        &conn,
        held[0].id,
        STATE_SETTLED,
        OUTCOME_BILLED,
        300,
        "test",
    )
    .unwrap();
    assert!(
        !checkpoint(&conn, 1, "req-ckpt", 1, 500).unwrap(),
        "a closed intent accepts no more evidence"
    );
    assert!(
        !checkpoint(&conn, 2, "req-ckpt", 1, 500).unwrap(),
        "another key matches nothing"
    );
}

#[test]
fn delivered_usage_ignores_race_losers_and_other_keys() {
    let conn = db();
    conn.execute("INSERT INTO api_keys(key_hash) VALUES ('other-tenant')", [])
        .unwrap();
    conn.execute(
        "INSERT INTO usage(request_id, trace_id, provider_id, upstream_model_id, attempt, \
         combo_target_id, race_total, race_lost, total_ms, status_code, cost_usd, api_key_id) \
         VALUES ('req-3', 'fixture', 'fixture', 'fixture', 1, 9, 2, 1, 1, 200, 0.75, 1)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO usage(request_id, trace_id, provider_id, upstream_model_id, attempt, \
         combo_target_id, race_total, race_lost, total_ms, status_code, cost_usd, api_key_id) \
         VALUES ('req-3', 'fixture', 'fixture', 'fixture', 2, 9, 2, 0, 1, 200, 0.25, 1)",
        [],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO usage(request_id, trace_id, provider_id, upstream_model_id, attempt, \
         combo_target_id, race_total, race_lost, total_ms, status_code, cost_usd, api_key_id) \
         VALUES ('req-3', 'fixture', 'fixture', 'fixture', 3, 9, 1, 0, 1, 200, 0.5, 2)",
        [],
    )
    .unwrap();

    let evidence = delivered_usage(&conn, "req-3", 1)
        .unwrap()
        .expect("evidence");
    assert_eq!(evidence.attempt, 2, "the race loser is not billable");
    assert_eq!(evidence.cost_units, 250_000, "not the loser's cost");
    assert!(!evidence.client_response);
    assert!(
        delivered_usage(&conn, "req-3", 3).unwrap().is_none(),
        "another tenant's rows are never billed"
    );
    assert!(delivered_usage(&conn, "missing", 1).unwrap().is_none());
}

#[test]
fn delivered_usage_rounds_sub_micro_usd_cost_up_to_one_unit() {
    let conn = db();
    conn.execute(
        "INSERT INTO usage(request_id, trace_id, provider_id, upstream_model_id, attempt, \
         combo_target_id, race_total, race_lost, total_ms, status_code, cost_usd, api_key_id) \
         VALUES ('req-tiny', 'fixture', 'fixture', 'fixture', 1, 9, 1, 0, 1, 200, 0.0000002, 1)",
        [],
    )
    .unwrap();
    let evidence = delivered_usage(&conn, "req-tiny", 1)
        .unwrap()
        .expect("evidence");
    assert_eq!(
        evidence.cost_units, 1,
        "sub-0.5-micro-USD cost must round up to 1 micro-USD during recovery"
    );
}
