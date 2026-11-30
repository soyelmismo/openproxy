use super::super::*;
use super::{TestUsageParams, fresh_conn, insert};
use crate::usage::UsageFilter;
use rusqlite::params;

#[test]
fn race_stats_counts_races() {
    let (conn, _p) = fresh_conn();

    // 3 races × (1 winner + 1 loser) = 6 rows total, 3 distinct
    // request_ids, race_total = 2.
    for i in 0..3i64 {
        // winner
        insert(
            &conn,
            TestUsageParams {
                request_id: &format!("r-{i}"),
                trace_id: &format!("wt-{i}"),
                provider: "openrouter",
                model: "openai/gpt-4o",
                connect_ms: Some(50),
                ttft_ms: Some(200),
                total_ms: 1000,
                race_total: 2,
                ..Default::default()
            },
        );
        // loser
        insert(
            &conn,
            TestUsageParams {
                request_id: &format!("r-{i}"),
                trace_id: &format!("lt-{i}"),
                provider: "openrouter",
                model: "openai/gpt-4o",
                connect_ms: Some(60),
                total_ms: 1500,
                race_total: 2,
                race_lost: true,
                ..Default::default()
            },
        );
    }

    let s = race_stats(&conn, &UsageFilter::default()).expect("race_stats");
    assert_eq!(s.total_races, 3, "3 distinct request_ids in races");
    assert_eq!(s.winners, 3, "3 winners");
    assert_eq!(s.losers, 3, "3 losers");
}

#[test]
fn race_stats_ignores_non_races() {
    let (conn, _p) = fresh_conn();

    // 5 sequential (race_total=1) rows — must not contribute.
    for i in 0..5i64 {
        insert(
            &conn,
            TestUsageParams {
                request_id: &format!("seq-{i}"),
                trace_id: &format!("seqt-{i}"),
                provider: "openrouter",
                model: "openai/gpt-4o",
                connect_ms: Some(50),
                ttft_ms: Some(200),
                total_ms: 1000,
                ..Default::default()
            },
        );
    }
    // 1 race to ensure the function returns non-zero when races exist.
    insert(
        &conn,
        TestUsageParams {
            request_id: "race-only",
            trace_id: "race-only-w",
            provider: "openrouter",
            model: "openai/gpt-4o",
            connect_ms: Some(50),
            ttft_ms: Some(200),
            total_ms: 1000,
            race_total: 2,
            ..Default::default()
        },
    );
    insert(
        &conn,
        TestUsageParams {
            request_id: "race-only",
            trace_id: "race-only-l",
            provider: "openrouter",
            model: "openai/gpt-4o",
            connect_ms: Some(60),
            total_ms: 1500,
            race_total: 2,
            race_lost: true,
            ..Default::default()
        },
    );

    let s = race_stats(&conn, &UsageFilter::default()).expect("race_stats");
    assert_eq!(s.total_races, 1, "only the race counted");
    assert_eq!(s.winners, 1);
    assert_eq!(s.losers, 1);
}

#[test]
fn race_stats_wins_by_target() {
    let (conn, _p) = fresh_conn();

    // Need combo_targets rows to resolve priority_order via the LEFT JOIN.
    // The schema requires a combo + combo_targets with valid FKs.
    conn.execute(
        "INSERT INTO providers (id, name, base_url, auth_type, format) \
         VALUES ('openrouter', 'OpenRouter', 'https://x', 'bearer', 'openai')",
        [],
    )
    .expect("provider");
    conn.execute(
        "INSERT INTO combos (name, strategy, race_size) VALUES ('c1', 'priority', 2)",
        [],
    )
    .expect("combo");
    let combo_id: i64 = conn
        .query_row("SELECT id FROM combos WHERE name='c1'", [], |r| r.get(0))
        .expect("combo id");
    conn.execute(
        "INSERT INTO models (provider_id, model_id, target_format) \
         VALUES ('openrouter', 'openai/gpt-4o', 'openai')",
        [],
    )
    .expect("model");
    let model_row_id: i64 = conn
        .query_row(
            "SELECT id FROM models WHERE provider_id='openrouter'",
            [],
            |r| r.get(0),
        )
        .expect("model id");
    // Two targets with priority 10 and 20.
    conn.execute(
        "INSERT INTO combo_targets (combo_id, provider_id, account_id, model_row_id, priority_order) \
         VALUES (?1, 'openrouter', NULL, ?2, 10)",
        params![combo_id, model_row_id],
    )
    .expect("target 1");
    let target5: i64 = conn
        .query_row(
            "SELECT id FROM combo_targets WHERE priority_order=10",
            [],
            |r| r.get(0),
        )
        .expect("target5");
    conn.execute(
        "INSERT INTO combo_targets (combo_id, provider_id, account_id, model_row_id, priority_order) \
         VALUES (?1, 'openrouter', NULL, ?2, 20)",
        params![combo_id, model_row_id],
    )
    .expect("target 2");
    let target7: i64 = conn
        .query_row(
            "SELECT id FROM combo_targets WHERE priority_order=20",
            [],
            |r| r.get(0),
        )
        .expect("target7");

    // Race 1: target5 wins.
    insert(
        &conn,
        TestUsageParams {
            request_id: "race-A",
            trace_id: "race-A-w",
            provider: "openrouter",
            model: "openai/gpt-4o",
            connect_ms: Some(50),
            ttft_ms: Some(200),
            total_ms: 1000,
            race_total: 2,
            combo_target_id: Some(target5),
            ..Default::default()
        },
    );
    insert(
        &conn,
        TestUsageParams {
            request_id: "race-A",
            trace_id: "race-A-l",
            provider: "openrouter",
            model: "openai/gpt-4o",
            connect_ms: Some(60),
            total_ms: 1500,
            race_total: 2,
            race_lost: true,
            combo_target_id: Some(target7),
            ..Default::default()
        },
    );
    // Race 2: target5 wins again.
    insert(
        &conn,
        TestUsageParams {
            request_id: "race-B",
            trace_id: "race-B-w",
            provider: "openrouter",
            model: "openai/gpt-4o",
            connect_ms: Some(50),
            ttft_ms: Some(200),
            total_ms: 1000,
            race_total: 2,
            combo_target_id: Some(target5),
            ..Default::default()
        },
    );
    insert(
        &conn,
        TestUsageParams {
            request_id: "race-B",
            trace_id: "race-B-l",
            provider: "openrouter",
            model: "openai/gpt-4o",
            connect_ms: Some(60),
            total_ms: 1500,
            race_total: 2,
            race_lost: true,
            combo_target_id: Some(target7),
            ..Default::default()
        },
    );
    // Race 3: target7 wins.
    insert(
        &conn,
        TestUsageParams {
            request_id: "race-C",
            trace_id: "race-C-w",
            provider: "openrouter",
            model: "openai/gpt-4o",
            connect_ms: Some(50),
            ttft_ms: Some(200),
            total_ms: 1000,
            race_total: 2,
            combo_target_id: Some(target7),
            ..Default::default()
        },
    );
    insert(
        &conn,
        TestUsageParams {
            request_id: "race-C",
            trace_id: "race-C-l",
            provider: "openrouter",
            model: "openai/gpt-4o",
            connect_ms: Some(60),
            total_ms: 1500,
            race_total: 2,
            race_lost: true,
            combo_target_id: Some(target5),
            ..Default::default()
        },
    );

    let s = race_stats(&conn, &UsageFilter::default()).expect("race_stats");
    assert_eq!(s.total_races, 3);
    assert_eq!(s.winners, 3);
    assert_eq!(s.losers, 3);

    // target5 has 2 wins, target7 has 1 → ordered by count DESC.
    assert_eq!(s.wins_by_target.len(), 2);
    assert_eq!(s.wins_by_target[0], (target5, 2));
    assert_eq!(s.wins_by_target[1], (target7, 1));

    // avg_winner_position: target5 has priority 10 (x2), target7 has
    // priority 20 (x1). Mean = (10 + 10 + 20) / 3 = 13.333...
    let avg = s.avg_winner_position.expect("avg_winner_position present");
    assert!(
        (avg - (40.0 / 3.0)).abs() < 1e-9,
        "avg_winner_position = 40/3, got {avg}"
    );

    // MVP reserves this metric; we always return None.
    assert_eq!(s.avg_ttft_savings_ms, None);
}

#[test]
fn race_stats_date_filter_matches_space_format_rows() {
    let (conn, _p) = fresh_conn();

    // The race WHERE clause rewrites `created_at` -> `usage.created_at`
    // via string replace. The date bounds must stay a parameterized
    // `datetime(?)` so the replacement is valid and the comparison works
    // against space-format rows.
    let insert_at = |request_id: &str, created_at: &str, race_lost: bool| {
        insert(
            &conn,
            TestUsageParams {
                request_id,
                trace_id: "t-1",
                provider: "openrouter",
                model: "openai/gpt-4o",
                connect_ms: Some(50),
                total_ms: 1000,
                race_total: 2,
                race_lost,
                created_at: Some(created_at),
                ..Default::default()
            },
        );
    };
    insert_at("before-window", "2026-06-14 23:00:00", false);
    insert_at("in-window", "2026-06-15 09:00:00", false);
    insert_at("after-window", "2026-06-16 08:00:00", true);

    let f = UsageFilter {
        from: Some("2026-06-15T00:00:00Z".to_string()),
        to: Some("2026-06-16T00:00:00Z".to_string()),
        ..Default::default()
    };
    let s = race_stats(&conn, &f).expect("race_stats");
    assert_eq!(
        s.total_races, 1,
        "only the in-window race survives the date filter"
    );
    assert_eq!(s.winners, 1);
    assert_eq!(s.losers, 0);
}

#[test]
fn analytics_where_scope_public_ignores_internal_account_id() {
    use crate::usage::analytics::filter::PublicScope;
    use openproxy_types::ids::AccountId;

    let f = UsageFilter {
        account_id: Some(AccountId(99)),
        scope_public: Some(PublicScope {
            excluded_public: vec![],
            allowed_providers: None,
            allowed_models: None,
        }),
        ..Default::default()
    };
    let w = super::super::BuiltWhere::from_filter(&f);
    assert!(
        !w.sql.contains("account_id"),
        "scope_public must not emit account_id predicate, got: {}",
        w.sql
    );
    assert!(
        w.params.is_empty(),
        "scope_public must not bind account_id param"
    );
}

#[test]
fn race_stats_sql_aggregation_handles_empty_and_null_targets() {
    let (conn, _p) = fresh_conn();

    let empty = race_stats(&conn, &UsageFilter::default()).expect("empty race_stats");
    assert_eq!(empty.total_races, 0);
    assert_eq!(empty.winners, 0);
    assert_eq!(empty.losers, 0);
    assert_eq!(empty.avg_winner_position, None);
    assert!(empty.wins_by_target.is_empty());

    // Race with winner having NULL combo_target_id and two losers
    insert(
        &conn,
        TestUsageParams {
            request_id: "r-null",
            trace_id: "t-win",
            provider: "openrouter",
            model: "openai/gpt-4o",
            total_ms: 500,
            race_total: 3,
            race_lost: false,
            combo_target_id: None,
            ..Default::default()
        },
    );
    insert(
        &conn,
        TestUsageParams {
            request_id: "r-null",
            trace_id: "t-l1",
            provider: "openrouter",
            model: "openai/gpt-4o",
            total_ms: 800,
            race_total: 3,
            race_lost: true,
            combo_target_id: None,
            ..Default::default()
        },
    );
    insert(
        &conn,
        TestUsageParams {
            request_id: "r-null",
            trace_id: "t-l2",
            provider: "openrouter",
            model: "openai/gpt-4o",
            total_ms: 900,
            race_total: 3,
            race_lost: true,
            combo_target_id: None,
            ..Default::default()
        },
    );

    let s = race_stats(&conn, &UsageFilter::default()).expect("race_stats");
    assert_eq!(s.total_races, 1);
    assert_eq!(s.winners, 1);
    assert_eq!(s.losers, 2);
    assert_eq!(s.avg_winner_position, None);
    assert!(s.wins_by_target.is_empty());
}

#[test]
fn unified_built_where_executes_key_kind_and_scope_public_in_latency_and_race_stats() {
    use crate::analytics::latency_percentiles;
    use crate::usage::analytics::filter::{KeyKind, PublicScope};
    use openproxy_types::ids::{AccountId, ProviderId};

    let (conn, _p) = fresh_conn();

    // Seed two API keys: personal (id=101) and customer (id=102)
    conn.execute_batch(
        "INSERT INTO api_keys (id, label, key_hash, key_prefix, kind, created_at) VALUES
            (101, 'op-key', 'hash-101', 'opk', 'personal', '2026-01-01T00:00:00Z'),
            (102, 'cust-key', 'hash-102', 'ck', 'customer', '2026-01-01T00:00:00Z');
         INSERT INTO providers (id, name, base_url, format, auth_type, active) VALUES
            ('prov-a', 'Prov A', 'https://a.example.com', 'openai', 'bearer', 1),
            ('prov-b', 'Prov B', 'https://b.example.com', 'openai', 'bearer', 1);
         INSERT INTO models (id, provider_id, model_id, target_format) VALUES
            (501, 'prov-a', 'pub/allowed', 'openai'),
            (502, 'prov-b', 'pub/blocked', 'openai');
         INSERT INTO combos (id, name, strategy) VALUES
            (601, 'pub-combo', 'priority'),
            (602, 'excluded-combo', 'priority');
         INSERT INTO usage (
            request_id, trace_id, attempt, provider_id, account_id,
            upstream_model_id, combo_id, model_row_id, api_key_id,
            total_ms, status_code, race_total, race_lost, created_at
         ) VALUES
            ('rk-pers', 't-p1', 1, 'prov-a', 11, 'pub/allowed', NULL, 501, 101, 100, 200, 2, 0, '2026-06-15 10:00:00'),
            ('rk-cust-dir', 't-c1', 1, 'prov-a', 22, 'pub/allowed', NULL, 501, 102, 200, 200, 2, 0, '2026-06-15 10:01:00'),
            ('rk-cust-blk', 't-c2', 1, 'prov-b', 22, 'pub/blocked', NULL, 502, 102, 300, 200, 2, 0, '2026-06-15 10:02:00'),
            ('rk-cust-cmb', 't-c3', 1, 'prov-b', 33, 'internal-hidden', 601, 502, 102, 400, 200, 2, 0, '2026-06-15 10:03:00'),
            ('rk-cust-exc', 't-c4', 1, 'prov-b', 33, 'internal-hidden', 602, 502, 102, 500, 200, 2, 0, '2026-06-15 10:04:00');",
    )
    .expect("seed key_kind + scope_public fixture");

    // 1) key_kind = Personal must only match the 1 personal row in both latency_percentiles and race_stats
    let f_personal = UsageFilter {
        key_kind: Some(KeyKind::Personal),
        ..Default::default()
    };
    let lat_p = latency_percentiles(&conn, &f_personal).expect("latency personal");
    assert_eq!(lat_p.samples, 1);
    let race_p = race_stats(&conn, &f_personal).expect("race personal");
    assert_eq!(race_p.total_races, 1);
    assert_eq!(race_p.winners, 1);

    // 2) key_kind = Customer must match the 4 customer rows
    let f_customer = UsageFilter {
        key_kind: Some(KeyKind::Customer),
        ..Default::default()
    };
    let lat_c = latency_percentiles(&conn, &f_customer).expect("latency customer");
    assert_eq!(lat_c.samples, 4);
    let race_c = race_stats(&conn, &f_customer).expect("race customer");
    assert_eq!(race_c.total_races, 4);

    // 3) scope_public with allowed_providers=['prov-a'], allowed_models=['pub/allowed'],
    //    excluded_public=['excluded-combo'], plus bogus internal account_id/provider_id that MUST be ignored.
    //    Visible rows: rk-pers (direct allowed), rk-cust-dir (direct allowed), rk-cust-cmb (combo not excluded) => 3 rows.
    let f_pub = UsageFilter {
        provider_id: Some(ProviderId::new("nonexistent-provider")),
        account_id: Some(AccountId(9999)),
        scope_public: Some(PublicScope {
            excluded_public: vec!["excluded-combo".to_string()],
            allowed_providers: Some(vec!["prov-a".to_string()]),
            allowed_models: Some(vec!["pub/allowed".to_string()]),
        }),
        ..Default::default()
    };
    let lat_pub = latency_percentiles(&conn, &f_pub).expect("latency scope_public");
    assert_eq!(lat_pub.samples, 3);
    let race_pub = race_stats(&conn, &f_pub).expect("race scope_public");
    assert_eq!(race_pub.total_races, 3);
    assert_eq!(race_pub.winners, 3);
}
