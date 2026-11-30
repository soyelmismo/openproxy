//! Regression contract verifying partial/targeted SQLite indexes from migration
//! `000148_usage_and_models_perf_indexes.sql` are selected by `EXPLAIN QUERY PLAN`
//! and redundant indexes were removed.

use rusqlite::Connection;

fn explain_plan(conn: &Connection, sql: &str) -> rusqlite::Result<String> {
    let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
    let details = stmt
        .query_map([], |row| row.get::<_, String>(3))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(details.join("\n"))
}

#[test]
fn partial_and_targeted_perf_indexes_are_used_and_redundant_ones_dropped()
-> Result<(), Box<dyn std::error::Error>> {
    let conn = openproxy_db::testing::open_in_memory();

    // (a) Recording body pruning must use partial index idx_usage_recording_bodies.
    let plan_recording = explain_plan(
        &conn,
        "UPDATE usage SET request_body_json = NULL          WHERE created_at <= datetime('now', '-300 seconds')            AND (request_body_json IS NOT NULL                 OR response_body_json IS NOT NULL                 OR request_headers IS NOT NULL                 OR response_headers IS NOT NULL)",
    )?;
    assert!(
        plan_recording.contains("idx_usage_recording_bodies"),
        "expected idx_usage_recording_bodies in plan:\n{plan_recording}"
    );

    // (b) Trace lookup must use idx_usage_trace_id.
    let plan_trace = explain_plan(&conn, "SELECT id FROM usage WHERE trace_id = 't1'")?;
    assert!(
        plan_trace.contains("idx_usage_trace_id"),
        "expected idx_usage_trace_id in plan:\n{plan_trace}"
    );

    // (c) Zero/null cost scan must use partial covering index idx_usage_zero_or_null_cost.
    let plan_zero_cost = explain_plan(
        &conn,
        "SELECT DISTINCT provider_id, upstream_model_id FROM usage          WHERE (cost_usd = 0.0 OR cost_usd IS NULL)",
    )?;
    assert!(
        plan_zero_cost.contains("idx_usage_zero_or_null_cost"),
        "expected idx_usage_zero_or_null_cost in plan:\n{plan_zero_cost}"
    );

    // (d) Model expiration lookup must use partial index idx_models_expires_at.
    let plan_expires = explain_plan(
        &conn,
        "SELECT id FROM models WHERE expires_at IS NOT NULL AND expires_at <= '2026-01-01'",
    )?;
    assert!(
        plan_expires.contains("idx_models_expires_at"),
        "expected idx_models_expires_at in plan:\n{plan_expires}"
    );

    // (e) Redundant indexes must no longer exist in sqlite_master.
    for redundant in [
        "idx_usage_api_key",
        "idx_usage_created",
        "idx_usage_client_response",
    ] {
        let exists: i64 = conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = ?1",
            [redundant],
            |r| r.get(0),
        )?;
        assert_eq!(
            exists, 0,
            "redundant index `{redundant}` should have been dropped"
        );
    }

    Ok(())
}
