use super::*;
use crate::app_config::{
    load_usage_daily_rollup_retention_days_from_db, load_usage_retention_days_from_db,
    save_usage_daily_rollup_retention_days_to_db, save_usage_retention_days_to_db,
};
use crate::test_db::open_in_memory;

fn insert_usage_row(
    conn: &Connection,
    request_id: &str,
    trace_id: &str,
    provider_id: &str,
    upstream_model_id: &str,
    api_key_id: Option<i64>,
    account_id: Option<i64>,
    combo_id: Option<i64>,
    model_row_id: Option<i64>,
    status_code: i64,
    race_lost: i64,
    prompt_tokens: i64,
    completion_tokens: i64,
    cached_tokens: i64,
    cost_usd: Option<f64>,
    connect_ms: Option<i64>,
    ttft_ms: Option<i64>,
    total_ms: i64,
    compression_pct: Option<f64>,
    created_at: &str,
) {
    conn.execute(
        "INSERT INTO usage (
            request_id, trace_id, provider_id, upstream_model_id,
            api_key_id, account_id, combo_id, model_row_id,
            status_code, race_lost, prompt_tokens, completion_tokens, cached_tokens,
            cost_usd, connect_ms, ttft_ms, total_ms, compression_savings_pct, created_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19)",
        params![
            request_id,
            trace_id,
            provider_id,
            upstream_model_id,
            api_key_id,
            account_id,
            combo_id,
            model_row_id,
            status_code,
            race_lost,
            prompt_tokens,
            completion_tokens,
            cached_tokens,
            cost_usd,
            connect_ms,
            ttft_ms,
            total_ms,
            compression_pct,
            created_at,
        ],
    )
    .unwrap();
}

#[test]
fn test_rollup_and_prune_atomic_exact_totals_and_disjointness() {
    let conn = open_in_memory();
    conn.execute("PRAGMA foreign_keys = OFF", []).unwrap();

    // Two old rows (2026-12-01, >7d before 2026-12-20T09:00:00Z) in same bucket:
    // one success winner + one 500 error.
    insert_usage_row(
        &conn,
        "req-1",
        "trace-1",
        "openai",
        "gpt-5",
        Some(42),
        Some(7),
        Some(3),
        Some(11),
        200,
        0,
        1000,
        500,
        200,
        Some(0.0125),
        Some(30),
        Some(120),
        900,
        Some(12.5),
        "2026-12-01 10:00:00",
    );
    insert_usage_row(
        &conn,
        "req-2",
        "trace-2",
        "openai",
        "gpt-5",
        Some(42),
        Some(7),
        Some(3),
        Some(11),
        500,
        0,
        0,
        0,
        0,
        None,
        None,
        None,
        400,
        None,
        "2026-12-01 11:00:00",
    );
    // One recent row (2026-12-19, within 7d window): must stay in `usage`.
    insert_usage_row(
        &conn,
        "req-3",
        "trace-3",
        "openai",
        "gpt-5",
        Some(42),
        Some(7),
        Some(3),
        Some(11),
        200,
        0,
        300,
        100,
        0,
        Some(0.005),
        Some(20),
        Some(80),
        500,
        None,
        "2026-12-19 10:00:00",
    );

    let rep = rollup_and_prune_usage_rows_at(&conn, 7, "2026-12-20T09:00:00Z").unwrap();
    assert_eq!(rep.pruned_usage_rows, 2);
    assert_eq!(rep.upserted_daily_buckets, 1);

    // Remaining raw usage must contain only req-3 (strict disjointness).
    let raw_count: i64 = conn
        .query_row("SELECT COUNT(*) FROM usage", [], |r| r.get(0))
        .unwrap();
    assert_eq!(raw_count, 1);

    // Second pass at same timestamp is an idempotent no-op (zero double counting).
    let rep2 = rollup_and_prune_usage_rows_at(&conn, 7, "2026-12-20T09:00:00Z").unwrap();
    assert_eq!(rep2, RollupPruneReport::default());

    // Verify exact rolled-up metrics in usage_daily_rollups.
    let (
        unique_req,
        all_req,
        total_rows,
        winners,
        errors,
        prompt_tok,
        comp_tok,
        cached_tok,
        cost_micros,
        total_ms_sum,
        total_ms_cnt,
        ttft_sum,
        ttft_cnt,
        comp_x100,
        comp_cnt,
    ): (
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
    ) = conn
        .query_row(
            "SELECT unique_requests, all_requests, total_rows, winners, errors,
                    prompt_tokens, completion_tokens, cached_tokens, cost_micros,
                    total_ms_sum, total_ms_count, success_ttft_ms_sum, success_ttft_ms_count,
                    compression_pct_x100_sum, compression_pct_count
             FROM usage_daily_rollups
             WHERE api_key_id = 42",
            [],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                    r.get(7)?,
                    r.get(8)?,
                    r.get(9)?,
                    r.get(10)?,
                    r.get(11)?,
                    r.get(12)?,
                    r.get(13)?,
                    r.get(14)?,
                ))
            },
        )
        .unwrap();

    assert_eq!(unique_req, 1);
    assert_eq!(all_req, 2);
    assert_eq!(total_rows, 2);
    assert_eq!(winners, 1);
    assert_eq!(errors, 1);
    assert_eq!(prompt_tok, 1000);
    assert_eq!(comp_tok, 500);
    assert_eq!(cached_tok, 200);
    assert_eq!(cost_micros, 12_500);
    assert_eq!(total_ms_sum, 1300);
    assert_eq!(total_ms_cnt, 2);
    assert_eq!(ttft_sum, 120);
    assert_eq!(ttft_cnt, 1);
    assert_eq!(comp_x100, 1250);
    assert_eq!(comp_cnt, 1);
}

#[test]
fn test_compact_daily_to_monthly_only_folds_complete_past_months() {
    let conn = open_in_memory();
    conn.execute("PRAGMA foreign_keys = OFF", []).unwrap();

    // Two days in Jan 2026 (>180d before 2026-12-20 -> complete past month, must fold into 202601)
    insert_usage_row(
        &conn, "r1", "t1", "anthropic", "claude-opus", Some(10), None, None, None,
        200, 0, 100, 50, 0, Some(0.01), None, Some(100), 500, None, "2026-01-05 10:00:00",
    );
    insert_usage_row(
        &conn, "r2", "t2", "anthropic", "claude-opus", Some(10), None, None, None,
        200, 0, 200, 80, 0, Some(0.02), None, Some(140), 700, None, "2026-01-20 10:00:00",
    );
    // One day in June 2026 (2026-12-20 - 180d = 2026-06-23 -> start of month = 2026-06-01).
    // 2026-06-15 is in the boundary month so it must stay in `usage_daily_rollups`.
    insert_usage_row(
        &conn, "r3", "t3", "anthropic", "claude-opus", Some(10), None, None, None,
        200, 0, 400, 120, 0, Some(0.04), None, Some(90), 300, None, "2026-06-15 10:00:00",
    );

    let rep = rollup_and_prune_usage_rows_at(&conn, 7, "2026-12-20T09:00:00Z").unwrap();
    assert_eq!(rep.pruned_usage_rows, 3);
    assert_eq!(rep.upserted_daily_buckets, 3);

    let mrep = compact_daily_to_monthly_at(&conn, 180, "2026-12-20T09:00:00Z").unwrap();
    assert_eq!(mrep.compacted_daily_rows, 2);
    assert_eq!(mrep.upserted_monthly_buckets, 1);

    // Boundary month row stays in daily rollups.
    let remaining_daily: i64 = conn
        .query_row("SELECT COUNT(*) FROM usage_daily_rollups", [], |r| r.get(0))
        .unwrap();
    assert_eq!(remaining_daily, 1);

    // Monthly rollup has exact combined totals for 202601.
    let (month_num, unique_req, prompt_tok, cost_micros): (i64, i64, i64, i64) = conn
        .query_row(
            "SELECT month_num, unique_requests, prompt_tokens, cost_micros
             FROM usage_monthly_rollups
             WHERE api_key_id = 10",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(month_num, 202601);
    assert_eq!(unique_req, 2);
    assert_eq!(prompt_tok, 300);
    assert_eq!(cost_micros, 30_000);
}

#[test]
fn test_usage_retention_app_config_roundtrip() {
    let conn = open_in_memory();
    assert_eq!(load_usage_retention_days_from_db(&conn).unwrap(), None);
    assert_eq!(
        load_usage_daily_rollup_retention_days_from_db(&conn).unwrap(),
        None
    );

    save_usage_retention_days_to_db(&conn, 14, 1_700_000_000).unwrap();
    save_usage_daily_rollup_retention_days_to_db(&conn, 365, 1_700_000_000).unwrap();

    assert_eq!(load_usage_retention_days_from_db(&conn).unwrap(), Some(14));
    assert_eq!(
        load_usage_daily_rollup_retention_days_from_db(&conn).unwrap(),
        Some(365)
    );
}
