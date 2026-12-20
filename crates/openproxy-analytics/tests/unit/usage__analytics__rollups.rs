use openproxy_db::test_db::open_in_memory;
use openproxy_db::usage_rollups::{compact_daily_to_monthly_at, rollup_and_prune_usage_rows_at};
use openproxy_types::ids::{ApiKeyId, ProviderId};
use rusqlite::{Connection, params};

use crate::usage::analytics::aggregates::{
    by_account, by_combo, by_day, by_model, by_provider, monthly_by_provider, summary,
};
use crate::usage::analytics::filter::{PublicScope, UsageFilter};

fn insert_row(
    conn: &Connection,
    req: &str,
    trace: &str,
    provider: &str,
    model: &str,
    api_key_id: Option<i64>,
    account_id: Option<i64>,
    combo_id: Option<i64>,
    status_code: i64,
    prompt_tokens: i64,
    completion_tokens: i64,
    cached_tokens: i64,
    cost_usd: f64,
    ttft_ms: Option<i64>,
    total_ms: i64,
    created_at: &str,
) {
    conn.execute(
        "INSERT INTO usage (
            request_id, trace_id, provider_id, upstream_model_id,
            api_key_id, account_id, combo_id, status_code, race_lost,
            prompt_tokens, completion_tokens, cached_tokens, cost_usd,
            ttft_ms, total_ms, created_at
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 0, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
        params![
            req,
            trace,
            provider,
            model,
            api_key_id,
            account_id,
            combo_id,
            status_code,
            prompt_tokens,
            completion_tokens,
            cached_tokens,
            cost_usd,
            ttft_ms,
            total_ms,
            created_at
        ],
    )
    .unwrap();
}

#[test]
fn three_tier_rollups_match_raw_usage_exactly_without_double_counting() {
    let conn = open_in_memory();
    conn.execute("PRAGMA foreign_keys = OFF", []).unwrap();
    conn.execute(
        "INSERT INTO combos (id, name, strategy) VALUES (9, 'fast-combo', 'priority')",
        [],
    )
    .unwrap();

    // Tier 3 (cold): Jan 2026 (>180d before 2026-12-20 -> monthly rollup 202601)
    insert_row(
        &conn, "r-jan-1", "t-jan-1", "openai", "gpt-5", Some(101), Some(1), Some(9),
        200, 1000, 400, 100, 0.025, Some(100), 800, "2026-01-10 12:00:00",
    );
    insert_row(
        &conn, "r-jan-2", "t-jan-2", "anthropic", "claude-opus", Some(202), Some(2), None,
        500, 0, 0, 0, 0.0, None, 300, "2026-01-15 12:00:00",
    );

    // Tier 2 (warm): Nov 2026 (between 7d and 180d -> daily rollup)
    insert_row(
        &conn, "r-nov-1", "t-nov-1", "openai", "gpt-5", Some(101), Some(1), Some(9),
        200, 2000, 600, 200, 0.050, Some(200), 1000, "2026-11-25 14:00:00",
    );

    // Tier 1 (hot): Dec 19, 2026 (within 7d -> stays in raw `usage`)
    insert_row(
        &conn, "r-dec-1", "t-dec-1", "openai", "gpt-5", Some(101), Some(1), Some(9),
        200, 500, 100, 50, 0.015, Some(150), 600, "2026-12-19 18:00:00",
    );

    let all_time = UsageFilter::default();

    // Capture baseline BEFORE any rollup or pruning.
    let base_sum = summary(&conn, &all_time).unwrap();
    let base_prov = by_provider(&conn, &all_time).unwrap();
    let base_model = by_model(&conn, &all_time).unwrap();
    let base_monthly = monthly_by_provider(&conn, &all_time).unwrap();
    let base_acct = by_account(&conn, &all_time).unwrap();
    let base_combo = by_combo(&conn, &all_time).unwrap();

    // Step 1: Rollup & prune raw rows older than 7 days -> 2 tiers (hot + daily)
    let rep = rollup_and_prune_usage_rows_at(&conn, 7, "2026-12-20T09:00:00Z").unwrap();
    assert_eq!(rep.pruned_usage_rows, 3);

    let s2 = summary(&conn, &all_time).unwrap();
    assert_eq!(s2.unique_requests, base_sum.unique_requests);
    assert_eq!(s2.all_requests, base_sum.all_requests);
    assert_eq!(s2.errors, base_sum.errors);
    assert_eq!(s2.total_prompt_tokens, base_sum.total_prompt_tokens);
    assert_eq!(s2.total_completion_tokens, base_sum.total_completion_tokens);
    assert_eq!(s2.total_cached_tokens, base_sum.total_cached_tokens);
    assert!((s2.total_cost_usd - base_sum.total_cost_usd).abs() < 1e-6);
    assert!((s2.avg_total_ms - base_sum.avg_total_ms).abs() < 1e-6);
    assert!((s2.avg_ttft_ms.unwrap() - base_sum.avg_ttft_ms.unwrap()).abs() < 1e-6);

    // Step 2: Compact complete months >180d -> all 3 tiers active (hot + daily + monthly)
    let mrep = compact_daily_to_monthly_at(&conn, 180, "2026-12-20T09:00:00Z").unwrap();
    assert_eq!(mrep.compacted_daily_rows, 2);

    let s3 = summary(&conn, &all_time).unwrap();
    assert_eq!(s3.unique_requests, 3);
    assert_eq!(s3.all_requests, 4);
    assert_eq!(s3.errors, 1);
    assert_eq!(s3.total_prompt_tokens, 3500);
    assert_eq!(s3.total_completion_tokens, 1100);
    assert_eq!(s3.total_cached_tokens, 350);
    assert!((s3.total_cost_usd - 0.090).abs() < 1e-6);

    let p3 = by_provider(&conn, &all_time).unwrap();
    assert_eq!(p3.len(), base_prov.len());
    assert_eq!(p3[0].provider_id, "openai");
    assert_eq!(p3[0].unique_requests, 3);
    assert!((p3[0].total_cost_usd - 0.090).abs() < 1e-6);

    let m3 = by_model(&conn, &all_time).unwrap();
    assert_eq!(m3.len(), base_model.len());
    assert_eq!(m3[0].total_prompt_tokens, 3500);

    let mo3 = monthly_by_provider(&conn, &all_time).unwrap();
    assert_eq!(mo3.len(), base_monthly.len());
    assert_eq!(mo3[0].month, "2026-01");

    let d3 = by_day(&conn, &all_time).unwrap();
    assert_eq!(d3.len(), 3);
    assert_eq!(d3[0].date, "2026-01-01"); // compacted monthly bucket
    assert_eq!(d3[1].date, "2026-11-25"); // daily rollup bucket
    assert_eq!(d3[2].date, "2026-12-19"); // hot usage bucket

    let a3 = by_account(&conn, &all_time).unwrap();
    assert_eq!(a3.len(), base_acct.len());
    assert_eq!(a3[0].unique_requests, 3);

    let c3 = by_combo(&conn, &all_time).unwrap();
    assert_eq!(c3.len(), base_combo.len());
    assert_eq!(c3[0].requests, 3);
    assert_eq!(c3[0].ok_requests, 3);

    // Filter tests across all 3 tiers:
    // 1. Per API key (101 has 3 requests across all 3 tiers)
    let f_key = UsageFilter {
        api_key_id: Some(ApiKeyId(101)),
        ..Default::default()
    };
    let sk = summary(&conn, &f_key).unwrap();
    assert_eq!(sk.unique_requests, 3);
    assert_eq!(sk.errors, 0);

    // 2. Per provider ("anthropic" only exists in monthly cold tier!)
    let f_anth = UsageFilter {
        provider_id: Some(ProviderId::new("anthropic")),
        ..Default::default()
    };
    let sa = summary(&conn, &f_anth).unwrap();
    assert_eq!(sa.all_requests, 1);
    assert_eq!(sa.errors, 1);

    // 3. 30d window (2026-11-20 .. 2026-12-20): excludes Jan 2026, includes Nov 25 + Dec 19
    let f_30d = UsageFilter {
        from: Some("2026-11-20T09:00:00Z".into()),
        to: Some("2026-12-20T09:00:00Z".into()),
        ..Default::default()
    };
    let s30 = summary(&conn, &f_30d).unwrap();
    assert_eq!(s30.unique_requests, 2);
    assert_eq!(s30.total_prompt_tokens, 2500);

    // 4. Public scope sees combo alias across all 3 tiers
    let f_pub = UsageFilter {
        api_key_id: Some(ApiKeyId(101)),
        scope_public: Some(PublicScope::default()),
        ..Default::default()
    };
    let spub = by_provider(&conn, &f_pub).unwrap();
    assert_eq!(spub.len(), 1);
    assert_eq!(spub[0].provider_id, "fast-combo");
    assert_eq!(spub[0].unique_requests, 3);
}
