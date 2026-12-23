use super::*;

#[cfg(feature = "payments")]
#[test]
fn charged_units_records_what_the_debit_moved_and_leaves_the_price_alone() {
    let pool = DbPool::test_pool_with_prefix("openproxy-cost-charged-units").unwrap();
    let conn = pool.writer();
    conn.execute("INSERT INTO api_keys(key_hash) VALUES('charged-units')", [])
        .unwrap();
    let key = conn.last_insert_rowid();
    conn.execute("INSERT INTO credit_transactions(api_key_id,kind,amount_units,remaining_units) VALUES(?1,'grant',1000000,1000000)", [key])
        .unwrap();
    let mut input = test_input(1_000_000, 0, None, 100, USAGE_FLAG_CLIENT_RESPONSE);
    input.provider_id = ProviderId::new("openrouter");
    input.upstream_model_id = "openai/gpt-4o-mini".into();
    input.api_key_id = Some(openproxy_types::ids::ApiKeyId(key));

    let (id, row) = record_row(&conn, &input).unwrap();
    // 1M prompt tokens at 0.15 USD/1M = 0.15 USD = 150000 micro-USD.
    let cost = row.cost_usd.expect("the row is priced");
    assert!((cost - 0.15).abs() < 1e-9, "unexpected cost {cost}");
    assert_eq!(row.charged_units, Some(150_000));
    assert!(row.credits_debited);
    assert_eq!(
        row.charge_state(),
        openproxy_types::usage::ChargeState::Charged
    );

    let stored = projected_row(&conn, id.0);
    assert_eq!(stored.charged_units, Some(150_000));
    assert!(stored.credits_debited);
    assert_eq!(
        crate::credits_ledger::balance_units(&conn, key).unwrap(),
        850_000
    );
    // The calculated price is never rewritten by the charge bookkeeping.
    assert_eq!(stored.cost_usd, row.cost_usd);
}

/// The exact shape of the row that motivated the column: a priced 200 for a key
/// that holds no prepaid credits. The debit path runs, charges nothing, and the
/// row must say "not charged" instead of echoing the price as if it had been
/// billed.
#[cfg(feature = "payments")]
#[test]
fn priced_row_on_a_key_without_prepaid_credits_is_not_charged() {
    let pool = DbPool::test_pool_with_prefix("openproxy-cost-no-ledger").unwrap();
    let conn = pool.writer();
    conn.execute("INSERT INTO api_keys(key_hash) VALUES('no-ledger')", [])
        .unwrap();
    let key = conn.last_insert_rowid();
    let mut input = test_input(1_000_000, 0, None, 100, USAGE_FLAG_CLIENT_RESPONSE);
    input.provider_id = ProviderId::new("openrouter");
    input.upstream_model_id = "openai/gpt-4o-mini".into();
    input.api_key_id = Some(openproxy_types::ids::ApiKeyId(key));

    let (id, row) = record_row(&conn, &input).unwrap();
    assert!(row.cost_usd.is_some_and(|c| c > 0.0), "the row is priced");
    assert_eq!(
        row.charged_units,
        Some(0),
        "nothing left the balance, so nothing was charged"
    );
    assert!(row.credits_debited, "the debit path still ran");
    assert_eq!(
        row.charge_state(),
        openproxy_types::usage::ChargeState::NotCharged
    );

    let stored = projected_row(&conn, id.0);
    assert_eq!(stored.charged_units, Some(0));
    assert_eq!(crate::credits_ledger::balance_units(&conn, key).unwrap(), 0);
}

/// Historical rows have no recorded amount: marker clear means no debit ever
/// ran (not charged), marker set means the amount is unrecoverable (unknown).
/// Neither may be answered with `cost_usd`.
#[test]
fn historical_rows_report_not_charged_or_unknown_never_the_price() {
    let pool = DbPool::test_pool_with_prefix("openproxy-cost-historical").unwrap();
    let conn = pool.writer();
    let mut input = test_input(100, 200, Some(50), 500, 0);
    input.provider_id = ProviderId::new("openrouter");
    input.upstream_model_id = "openai/gpt-4o-mini".into();
    let (id, row) = record_row(&conn, &input).unwrap();
    assert_eq!(row.charged_units, None, "no debit was attempted");
    assert!(!row.credits_debited);
    assert_eq!(
        row.charge_state(),
        openproxy_types::usage::ChargeState::NotCharged
    );

    // Simulate a row billed before migration 132 existed.
    conn.execute(
        "UPDATE usage SET credits_debited = 1, charged_units = NULL WHERE id = ?1",
        [id.0],
    )
    .unwrap();
    let historical = projected_row(&conn, id.0);
    assert_eq!(historical.charged_units, None);
    assert!(historical.credits_debited);
    assert_eq!(
        historical.charge_state(),
        openproxy_types::usage::ChargeState::Unknown,
        "the marker alone cannot prove an amount"
    );
}

/// Política marketplace-cancel: una fila 499 (cancel del cliente) factura los
/// prompt tokens a precio de input uncached (no llegó el bloque de usage con
/// el reparto de caché) + los tokens entregados en vuelo. Los demás errores
/// siguen en coste 0.
#[test]
fn status_499_bills_full_uncached_input_and_partial_output() {
    let price = Some(crate::pricing::Price {
        input_per_1m: 3.0,
        output_per_1m: 15.0,
        cached_per_1m: Some(0.3),
        kind: crate::pricing::PriceKind::Chat,
        ..Default::default()
    });
    let mut input = test_input(1000, 500, None, 1, 0);
    input.status_code = 499;
    input.cached_tokens = None;
    let (cost, _) = super::compute(price, &input);
    let expected = 1000.0 / 1_000_000.0 * 3.0 + 500.0 / 1_000_000.0 * 15.0;
    assert!(
        cost.expect("499 must bill").close_to(expected),
        "cost {cost:?} != expected {expected}"
    );

    // Con cached declarado (llegó usage final: no es un cancel a medio
    // stream) el 2xx sí descuenta caché; el 499 lo ignora siempre.
    let mut delivered = test_input(1000, 500, None, 1, 0);
    delivered.status_code = 200;
    delivered.cached_tokens = Some(800);
    let (cost_ok, _) = super::compute(price, &delivered);
    let expected_cached =
        200.0 / 1_000_000.0 * 3.0 + 800.0 / 1_000_000.0 * 0.3 + 500.0 / 1_000_000.0 * 15.0;
    assert!(
        cost_ok.expect("2xx must bill").close_to(expected_cached),
        "cost {cost_ok:?} != expected {expected_cached}"
    );

    // Un upstream caído no se cobra al usuario.
    let mut upstream_err = test_input(1000, 500, None, 1, 0);
    upstream_err.status_code = 502;
    let (cost_err, _) = super::compute(price, &upstream_err);
    assert_eq!(cost_err, Some(0.0), "upstream errors must stay free");
}

trait CloseTo {
    fn close_to(&self, other: f64) -> bool;
}
impl CloseTo for f64 {
    fn close_to(&self, other: f64) -> bool {
        (self - other).abs() < 1e-9
    }
}

// --- Combo pricing schedules -------------------------------------------------

use openproxy_types::pricing_schedule::{
    OffPeakDate, PeakClock, PeakWindow, PricingRate, PricingSchedule,
};

/// A peak window that covers the whole week, so a record-time billing test is
/// independent of the wall clock. `00:00`–`23:59` plus the overnight
/// `23:59`–`00:00` tail leaves no minute uncovered.
fn always_peak_schedule(off_peak_dates: Vec<OffPeakDate>) -> PricingSchedule {
    PricingSchedule {
        timezone: "UTC".to_string(),
        peak: PricingRate {
            input_per_1m: 6.0,
            output_per_1m: 24.0,
            cached_per_1m: Some(3.0),
        },
        off_peak: PricingRate {
            input_per_1m: 2.0,
            output_per_1m: 8.0,
            cached_per_1m: None,
        },
        peak_windows: vec![
            PeakWindow {
                days: vec![1, 2, 3, 4, 5, 6, 7],
                start: PeakClock::parse("00:00").expect("start"),
                end: PeakClock::parse("23:59").expect("end"),
            },
            PeakWindow {
                days: vec![1, 2, 3, 4, 5, 6, 7],
                start: PeakClock::parse("23:59").expect("start"),
                end: PeakClock::parse("00:00").expect("end"),
            },
        ],
        off_peak_dates,
    }
}

fn seed_scheduled_combo(conn: &rusqlite::Connection, id: i64, schedule: &PricingSchedule) {
    let json = serde_json::to_string(schedule).expect("serialize schedule");
    conn.execute(
        "INSERT INTO combos (id, name, strategy, pricing_schedule) \
         VALUES (?1, ?2, 'priority', ?3)",
        rusqlite::params![id, format!("sched-{id}"), json],
    )
    .expect("seed scheduled combo");
}

fn cost_of(conn: &rusqlite::Connection, usage_id: i64) -> Option<f64> {
    conn.query_row(
        "SELECT cost_usd FROM usage WHERE id = ?1",
        rusqlite::params![usage_id],
        |r| r.get(0),
    )
    .expect("read cost")
}

#[test]
fn scheduled_combo_bills_the_peak_band_with_cached_split() {
    let pool = DbPool::test_pool_with_prefix("openproxy-cost-sched-peak").expect("open pool");
    let conn = pool.writer();
    seed_scheduled_combo(&conn, 950, &always_peak_schedule(Vec::new()));

    let mut input = test_input(1_000_000, 1_000_000, None, 1000, USAGE_FLAG_CLIENT_RESPONSE);
    input.combo_id = Some(openproxy_types::ids::ComboId(950));
    input.cached_tokens = Some(500_000);
    let (usage_id, _) = record_row(&conn, &input).expect("record scheduled row");

    // 500k uncached at 6.0 + 500k cached at 3.0 + 1M output at 24.0 = 28.5.
    let cost = cost_of(&conn, usage_id.0).expect("priced row");
    assert!((cost - 28.5).abs() < 1e-9, "peak band cost was {cost}");
}

#[test]
fn explicit_off_peak_date_bills_the_off_peak_band() {
    let pool = DbPool::test_pool_with_prefix("openproxy-cost-sched-offpeak").expect("open pool");
    let conn = pool.writer();
    let today =
        OffPeakDate::parse(&chrono::Utc::now().format("%Y-%m-%d").to_string()).expect("today");
    seed_scheduled_combo(&conn, 952, &always_peak_schedule(vec![today]));

    let mut input = test_input(1_000_000, 1_000_000, None, 1000, USAGE_FLAG_CLIENT_RESPONSE);
    input.combo_id = Some(openproxy_types::ids::ComboId(952));
    input.cached_tokens = Some(500_000);
    let (usage_id, _) = record_row(&conn, &input).expect("record off-peak row");

    // 500k uncached at 2.0 + 500k cached at the same 2.0 (no cached rate) + 1M
    // output at 8.0 = 10.0, never the peak band.
    let cost = cost_of(&conn, usage_id.0).expect("priced row");
    assert!((cost - 10.0).abs() < 1e-9, "off-peak band cost was {cost}");
}

#[test]
fn a_failing_upstream_on_a_scheduled_combo_stays_free() {
    let pool = DbPool::test_pool_with_prefix("openproxy-cost-sched-error").expect("open pool");
    let conn = pool.writer();
    seed_scheduled_combo(&conn, 953, &always_peak_schedule(Vec::new()));

    let mut input = test_input(1_000_000, 1_000_000, None, 1000, USAGE_FLAG_CLIENT_RESPONSE);
    input.combo_id = Some(openproxy_types::ids::ComboId(953));
    input.status_code = 502;
    let (usage_id, _) = record_row(&conn, &input).expect("record failed row");
    assert_eq!(cost_of(&conn, usage_id.0), Some(0.0));
}

#[test]
fn backfill_reprices_a_scheduled_combo_at_each_rows_own_band() {
    let pool = DbPool::test_pool_with_prefix("openproxy-cost-sched-backfill").expect("open pool");
    let conn = pool.writer();
    seed_scheduled_combo(&conn, 951, &weekday_window_schedule());

    let insert = |request_id: &str, created_at: &str, cost: f64| -> i64 {
        conn.execute(
            "INSERT INTO usage (request_id, trace_id, provider_id, upstream_model_id, attempt, \
             race_total, race_lost, total_ms, status_code, client_response, cost_usd, combo_id, \
             prompt_tokens, completion_tokens, created_at) \
             VALUES (?1, 'trace', 'test', 'test-model', 1, 1, 0, 1, 200, 1, ?2, 951, 1000000, \
             1000000, ?3)",
            rusqlite::params![request_id, cost, created_at],
        )
        .expect("seed usage row");
        conn.last_insert_rowid()
    };
    // 2026-11-16 is a Monday: 07:00 bills peak, 12:00 bills off-peak.
    let peak_row = insert("bf-peak", "2026-11-16 07:00:00", 0.0);
    let off_row = insert("bf-off", "2026-11-16 12:00:00", 0.0);
    let broken_row = insert("bf-broken", "not-a-timestamp", 0.0);

    let updated = backfill_usage_pricing(&conn).expect("backfill");

    // 6.0 + 24.0 for the peak row, 2.0 + 8.0 for the off-peak row — each at the
    // band its own timestamp falls in, never "today's" band for both.
    assert_eq!(cost_of(&conn, peak_row), Some(30.0));
    assert_eq!(cost_of(&conn, off_row), Some(10.0));
    // An unreadable timestamp is skipped, not guessed.
    assert_eq!(cost_of(&conn, broken_row), Some(0.0));
    assert_eq!(updated, 2);
}

/// A Monday-to-Friday `04:00`–`10:00` peak window: narrow enough that a test can
/// sit one second on either side of a boundary.
fn weekday_window_schedule() -> PricingSchedule {
    PricingSchedule {
        timezone: "UTC".to_string(),
        peak: PricingRate {
            input_per_1m: 6.0,
            output_per_1m: 24.0,
            cached_per_1m: None,
        },
        off_peak: PricingRate {
            input_per_1m: 2.0,
            output_per_1m: 8.0,
            cached_per_1m: None,
        },
        peak_windows: vec![PeakWindow {
            days: vec![1, 2, 3, 4, 5],
            start: PeakClock::parse("04:00").expect("start"),
            end: PeakClock::parse("10:00").expect("end"),
        }],
        off_peak_dates: Vec::new(),
    }
}

fn utc_at(
    y: i32,
    mo: u32,
    d: u32,
    h: u32,
    mi: u32,
    s: u32,
    nano: u32,
) -> chrono::DateTime<chrono::Utc> {
    chrono::NaiveDate::from_ymd_opt(y, mo, d)
        .expect("valid date")
        .and_hms_nano_opt(h, mi, s, nano)
        .expect("valid time")
        .and_utc()
}

/// The band and the stored timestamp must come from one instant: both edges of a
/// window, plus a sub-second instant that has to truncate to the second it is
/// billed at. `record_row_at` is the seam that makes this deterministic without
/// waiting on a clock.
#[test]
fn record_row_at_bills_the_band_of_the_instant_it_stores() {
    let pool = DbPool::test_pool_with_prefix("openproxy-cost-sched-edge").expect("open pool");
    let conn = pool.writer();
    seed_scheduled_combo(&conn, 955, &weekday_window_schedule());

    let mut input = test_input(1_000_000, 1_000_000, None, 1000, USAGE_FLAG_CLIENT_RESPONSE);
    input.combo_id = Some(openproxy_types::ids::ComboId(955));

    // 2026-11-16 is a Monday. (instant, stored created_at, billed cost)
    let cases = [
        // 999ms before the window opens: still off-peak, and the sub-second part
        // must not leak into either the band or the stored timestamp.
        (
            utc_at(2026, 11, 16, 3, 59, 59, 999_000_000),
            "2026-11-16 03:59:59",
            10.0,
        ),
        // First peak second.
        (
            utc_at(2026, 11, 16, 4, 0, 0, 0),
            "2026-11-16 04:00:00",
            30.0,
        ),
        // Last peak second.
        (
            utc_at(2026, 11, 16, 9, 59, 59, 0),
            "2026-11-16 09:59:59",
            30.0,
        ),
        // Window close is exclusive.
        (
            utc_at(2026, 11, 16, 10, 0, 0, 0),
            "2026-11-16 10:00:00",
            10.0,
        ),
    ];

    for (billed_at, stored, expected) in &cases {
        use chrono::Timelike;
        let truncated = billed_at
            .with_nanosecond(0)
            .expect("truncate to the second");
        let mut row_input = input.clone();
        row_input.request_id = RequestId::new();
        let (usage_id, row) =
            record_row_at(&conn, &row_input, *billed_at).expect("record row at instant");

        let cost = cost_of(&conn, usage_id.0).expect("priced row");
        assert!(
            (cost - expected).abs() < 1e-9,
            "cost at {stored} was {cost}, expected {expected}"
        );
        let persisted: String = conn
            .query_row(
                "SELECT created_at FROM usage WHERE id = ?1",
                rusqlite::params![usage_id.0],
                |r| r.get(0),
            )
            .expect("read created_at");
        // The stored instant is exactly the one the band was resolved at, so
        // re-pricing this row from its own timestamp reproduces this cost.
        assert_eq!(&persisted, stored, "stored created_at");
        assert_eq!(
            row.created_at,
            truncated.format("%Y-%m-%dT%H:%M:%SZ").to_string(),
            "broadcast row carries the same instant"
        );
        assert_eq!(
            crate::pricing::parse_usage_timestamp(&persisted),
            Some(truncated),
            "the stored timestamp parses back to the billing instant"
        );
    }
}

#[test]
fn analytics_reference_is_ignored_by_reservation_recording_and_backfill() {
    let pool = DbPool::test_pool_with_prefix("openproxy-reference-isolation").unwrap();
    let conn = pool.writer();
    conn.execute_batch(
        "INSERT INTO model_capabilities_sync
            (provider_id, model_id, pricing_input_per_1m, pricing_output_per_1m, pricing_model_key)
         VALUES ('catalog', 'base-model', 5.0, 7.0, 'base-model');
         INSERT INTO analytics_pricing_references VALUES
            ('test', 'test-model', 'catalog', 'base-model', 'not a tariff');",
    )
    .unwrap();
    assert!(pricing::lookup_for_request_conservative(&conn, "test", "test-model", None).is_none());
    assert!(pricing::lookup_for_usage_at(&conn, "test", "test-model", None, None).is_none());

    let input = test_input(1_000_000, 1_000_000, None, 1000, USAGE_FLAG_CLIENT_RESPONSE);
    let (id, _) = record_row(&conn, &input).unwrap();
    assert_eq!(cost_of(&conn, id.0), None);
    conn.execute(
        "UPDATE usage SET charged_units = 17, credits_debited = 3 WHERE id = ?1",
        [id.0],
    )
    .unwrap();
    assert_eq!(backfill_usage_pricing(&conn).unwrap(), 0);
    let accounting: (Option<f64>, i64, i64) = conn
        .query_row(
            "SELECT cost_usd, charged_units, credits_debited FROM usage WHERE id = ?1",
            [id.0],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(accounting, (None, 17, 3));
}

#[test]
fn backfill_usage_pricing_updates_daily_rollups_for_null_and_free_rows() {
    let pool = DbPool::test_pool_with_prefix("openproxy-rollup-backfill").unwrap();
    let conn = pool.writer();
    conn.execute_batch(
        "INSERT INTO model_capabilities_sync
            (provider_id, model_id, pricing_input_per_1m, pricing_output_per_1m, pricing_cached_per_1m, pricing_model_key, model_id_normalized)
         VALUES ('subq', 'subq-savant-1.5', 0.1, 0.5, 0.01, 'subqsavant15', 'subq-savant-1.5'),
                ('opencode-go', 'subq-savant-1.4-free', 0.0, 0.0, 0.0, 'subqsavant14', 'subq-savant-1.4'),
                ('subq', 'subq-savant-1.4', 0.1, 0.5, 0.01, 'subqsavant14', 'subq-savant-1.4');
         INSERT INTO analytics_dim_dict (id, kind, val) VALUES
            (1, 1, 'subq'),
            (2, 1, 'opencode-go'),
            (3, 2, 'subq-savant-latest'),
            (4, 2, 'subq-savant-1.4-free');
         INSERT INTO usage_daily_rollups
            (day_num, api_key_id, provider_sym, model_sym, account_id, combo_id, model_row_id,
             prompt_tokens, completion_tokens, cached_tokens, cost_micros, rows_with_null_pricing)
         VALUES
            (20440, 0, 1, 3, 0, 0, 0, 1000000, 100000, 500000, 0, 12),
            (20440, 0, 2, 4, 0, 0, 0, 2000000, 200000, 0, 0, 0);",
    )
    .unwrap();

    let updated = backfill_usage_pricing(&conn).unwrap();
    assert_eq!(updated, 2);

    // subq-savant-latest: 500k * 0.1 + 500k * 0.01 + 100k * 0.5 = 50_000 + 5_000 + 50_000 = 105_000 micros
    let (c1, n1): (i64, i64) = conn
        .query_row(
            "SELECT cost_micros, rows_with_null_pricing FROM usage_daily_rollups WHERE provider_sym = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((c1, n1), (105_000, 0));

    // opencode-go / subq-savant-1.4-free: 2M * 0.1 + 200k * 0.5 = 200_000 + 100_000 = 300_000 micros
    let (c2, n2): (i64, i64) = conn
        .query_row(
            "SELECT cost_micros, rows_with_null_pricing FROM usage_daily_rollups WHERE provider_sym = 2",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((c2, n2), (300_000, 0));

    // Idempotent on second pass.
    assert_eq!(backfill_usage_pricing(&conn).unwrap(), 0);
}
