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

    // (f) Migration 000149: latency_budget history query must use idx_usage_provider_model_row_created.
    let plan_latency = explain_plan(
        &conn,
        "SELECT ttft_ms FROM usage          WHERE provider_id = 'openai' AND model_row_id = 1            AND created_at >= datetime('now', '-14 days')          ORDER BY created_at DESC LIMIT 200",
    )?;
    assert!(
        plan_latency.contains("idx_usage_provider_model_row_created"),
        "expected idx_usage_provider_model_row_created in plan:\n{plan_latency}"
    );

    // (g) Migration 000149: free_proxies candidate fetch must use idx_free_proxies_status_priority_validated.
    let plan_proxies = explain_plan(
        &conn,
        "SELECT id FROM free_proxies          WHERE status = 'unknown'          ORDER BY priority DESC, last_validated ASC LIMIT 100",
    )?;
    assert!(
        plan_proxies.contains("idx_free_proxies_status_priority_validated"),
        "expected idx_free_proxies_status_priority_validated in plan:\n{plan_proxies}"
    );

    Ok(())
}

#[test]
fn prune_stale_and_excess_proxies_prefers_custom_and_alive_but_hard_caps_total()
-> Result<(), Box<dyn std::error::Error>> {
    let conn = openproxy_db::testing::open_in_memory();
    let now = chrono::Utc::now();
    let old_ts = (now - chrono::Duration::hours(48)).to_rfc3339();
    let recent_ts = (now - chrono::Duration::hours(1)).to_rfc3339();
    let mid_ts = (now - chrono::Duration::hours(2)).to_rfc3339();

    let rows = [
        (
            "custom-dead",
            "custom",
            "10.0.0.1",
            8080,
            "dead",
            0,
            &old_ts,
            &old_ts,
        ),
        (
            "custom-unknown",
            "custom",
            "10.0.0.2",
            8080,
            "unknown",
            0,
            &old_ts,
            &old_ts,
        ),
        (
            "alive-old",
            "proxifly",
            "10.0.0.3",
            8080,
            "alive",
            1,
            &old_ts,
            &old_ts,
        ),
        (
            "unknown-stale",
            "proxifly",
            "10.0.0.4",
            8080,
            "unknown",
            5,
            &old_ts,
            &old_ts,
        ),
        (
            "dead-recent-1",
            "proxifly",
            "10.0.0.5",
            8080,
            "dead",
            10,
            &recent_ts,
            &recent_ts,
        ),
        (
            "dead-recent-2",
            "proxifly",
            "10.0.0.6",
            8080,
            "dead",
            20,
            &recent_ts,
            &recent_ts,
        ),
        (
            "unknown-fresh-low",
            "proxifly",
            "10.0.0.7",
            8080,
            "unknown",
            1,
            &mid_ts,
            &mid_ts,
        ),
        (
            "unknown-fresh-high",
            "proxifly",
            "10.0.0.8",
            8080,
            "unknown",
            10,
            &recent_ts,
            &recent_ts,
        ),
    ];
    for (id, source, host, port, status, prio, last_val, updated) in rows {
        conn.execute(
            "INSERT INTO free_proxies (id, source, host, port, type, status, priority, last_validated, updated_at)              VALUES (?1, ?2, ?3, ?4, 'http', ?5, ?6, ?7, ?8)",
            rusqlite::params![id, source, host, port, status, prio, last_val, updated],
        )?;
    }

    let remaining_ids = |c: &Connection| -> rusqlite::Result<Vec<String>> {
        let mut stmt = c.prepare("SELECT id FROM free_proxies ORDER BY id ASC")?;
        stmt.query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()
    };

    // Pass 1: cap at 5 -> drops stale unknown (>24h), then drops the 2 recent dead rows
    // before touching fresh unknown, custom, or alive rows.
    let deleted_1 = openproxy_db::free_proxies::prune_stale_and_excess_proxies(&conn, 5, 24)?;
    assert_eq!(deleted_1, 3);
    assert_eq!(
        remaining_ids(&conn)?,
        vec![
            "alive-old",
            "custom-dead",
            "custom-unknown",
            "unknown-fresh-high",
            "unknown-fresh-low",
        ]
    );

    // Pass 2: cap at 4 -> drops lowest-priority / oldest fresh unknown.
    let deleted_2 = openproxy_db::free_proxies::prune_stale_and_excess_proxies(&conn, 4, 24)?;
    assert_eq!(deleted_2, 1);
    assert_eq!(
        remaining_ids(&conn)?,
        vec![
            "alive-old",
            "custom-dead",
            "custom-unknown",
            "unknown-fresh-high",
        ]
    );

    // Pass 3: cap at 1 -> hard cap wins: drop the remaining scraped rows first,
    // then custom dead, preserving only the last custom row.
    let deleted_3 = openproxy_db::free_proxies::prune_stale_and_excess_proxies(&conn, 1, 24)?;
    assert_eq!(deleted_3, 3);
    assert_eq!(remaining_ids(&conn)?, vec!["custom-unknown"]);

    Ok(())
}
