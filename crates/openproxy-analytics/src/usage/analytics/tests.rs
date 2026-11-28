use super::recent::map_usage_row;

/// Minimal schema for the `usage` table, matching only the columns
/// that `map_usage_row` reads (indices 0..=40).
const TEST_USAGE_SCHEMA: &str = "CREATE TABLE usage (
    id INTEGER PRIMARY KEY,
    request_id TEXT NOT NULL,
    trace_id TEXT NOT NULL,
    provider_id TEXT NOT NULL,
    upstream_model_id TEXT NOT NULL,
    status_code INTEGER NOT NULL,
    total_ms INTEGER NOT NULL,
    prompt_tokens INTEGER,
    completion_tokens INTEGER,
    cost_usd REAL,
    connect_ms INTEGER,
    ttft_ms INTEGER,
    request_body_json TEXT,
    response_body_json TEXT,
    request_headers TEXT,
    response_headers TEXT,
    error_msg_redacted TEXT,
    error_msg TEXT,
    race_total INTEGER NOT NULL DEFAULT 0,
    race_attempts INTEGER NOT NULL DEFAULT 0,
    is_streaming INTEGER NOT NULL DEFAULT 0,
    stream_complete INTEGER NOT NULL DEFAULT 0,
    race_lost INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    stop_reason TEXT,
    compression_savings_pct REAL,
    compression_techniques TEXT,
    client_response INTEGER NOT NULL DEFAULT 0,
    prompt_tokens_estimated INTEGER NOT NULL DEFAULT 0,
    completion_tokens_estimated INTEGER NOT NULL DEFAULT 0,
    endpoint_kind TEXT NOT NULL DEFAULT 'chat',
    proxy_url TEXT,
    proxy_status TEXT,
    is_proxy_rotated INTEGER NOT NULL DEFAULT 0,
    cached_tokens INTEGER,
    pii_redacted TEXT,
    api_key_id INTEGER,
    audio_ms INTEGER,
    session_hash INTEGER,
    charged_units INTEGER,
    credits_debited INTEGER NOT NULL DEFAULT 0
)";

#[test]
fn map_usage_row_basic() {
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute_batch(TEST_USAGE_SCHEMA).unwrap();
    conn.execute(
        "INSERT INTO usage (id, request_id, trace_id, provider_id, upstream_model_id,
            status_code, total_ms, prompt_tokens, completion_tokens, cost_usd,
            connect_ms, ttft_ms, request_body_json, response_body_json,
            request_headers, response_headers, error_msg_redacted, error_msg,
            race_total, race_attempts, is_streaming, stream_complete, race_lost,
            created_at, stop_reason, compression_savings_pct, compression_techniques,
            client_response, prompt_tokens_estimated, completion_tokens_estimated,
            endpoint_kind, proxy_url, proxy_status, is_proxy_rotated, cached_tokens, pii_redacted, api_key_id, audio_ms, session_hash,
            charged_units, credits_debited)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10,
                 ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18,
                 ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27,
                 ?28, ?29, ?30, ?31, ?32, ?33, ?34, ?35, ?36, ?37, ?38, ?39,
                 ?40, ?41)",
        rusqlite::params![
            42i64,
            "req-abc",
            "trace-xyz",
            "openai",
            "gpt-4o",
            200i64,
            150i64,
            100i64,
            50i64,
            0.003f64,
            10i64,
            25i64,
            r#"{"model":"gpt-4o"}"#,
            r#"{"choices":[]}"#,
            r#"{"content-type":"application/json"}"#,
            r#"{"x-request-id":"abc"}"#,
            Some("redacted err"),
            None::<String>,
            2i64,
            1i64,
            1i64,
            1i64,
            0i64,
            "2026-01-01T00:00:00Z",
            Some("stop"),
            Some(12.5f64),
            Some("gzip"),
            1i64,
            0i64,
            0i64,
            "chat",
            None::<String>,
            None::<String>,
            0i64,
            Some(20i64),
            Some("email: 1"),
            Some(777i64),
            None::<i64>,
            Some(123_456i64),
            Some(3_000i64),
            1i64,
        ],
    )
    .unwrap();

    let row = conn
        .query_row("SELECT * FROM usage WHERE id = 42", [], map_usage_row)
        .unwrap();

    assert_eq!(row.id.0, 42);
    assert_eq!(row.request_id, "req-abc");
    assert_eq!(row.trace_id, "trace-xyz");
    assert_eq!(row.provider_id.as_str(), "openai");
    assert_eq!(row.upstream_model_id, "gpt-4o");
    assert_eq!(row.status_code, 200);
    assert_eq!(row.total_ms, 150);
    assert_eq!(row.prompt_tokens, Some(100));
    assert_eq!(row.completion_tokens, Some(50));
    assert!((row.cost_usd.unwrap() - 0.003).abs() < f64::EPSILON);
    assert_eq!(row.connect_ms, Some(10));
    assert_eq!(row.ttft_ms, Some(25));
    assert_eq!(row.stop_reason.as_deref(), Some("stop"));
    assert_eq!(row.compression_savings_pct, Some(12.5));
    assert_eq!(row.compression_techniques.as_deref(), Some("gzip"));
    assert_eq!(row.pii_redacted.as_deref(), Some("email: 1"));
    assert_eq!(row.proxy_url, None);
    assert_eq!(row.proxy_status, None);
    assert_eq!(row.cached_tokens, Some(20));
    // flags: IS_STREAMING(2) | STREAM_COMPLETE(4) | CLIENT_RESPONSE(8) = 14
    assert_eq!(row.flags, 14);
    assert_eq!(row.api_key_id, Some(777));
    assert_eq!(row.session_hash, Some(123_456));
    assert_eq!(row.charged_units, Some(3_000));
    assert!(row.credits_debited);
    assert_eq!(
        row.charge_state(),
        openproxy_types::usage::ChargeState::Charged
    );
}

#[test]
fn map_usage_row_negative_total_ms_returns_error() {
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute_batch(TEST_USAGE_SCHEMA).unwrap();
    conn.execute_batch(
        "INSERT INTO usage (id, request_id, trace_id, provider_id, upstream_model_id,
            status_code, total_ms, prompt_tokens, completion_tokens, cost_usd,
            connect_ms, ttft_ms, request_body_json, response_body_json,
            request_headers, response_headers, error_msg_redacted, error_msg,
            race_total, race_attempts, is_streaming, stream_complete, race_lost,
            created_at, stop_reason, compression_savings_pct, compression_techniques,
            client_response, prompt_tokens_estimated, completion_tokens_estimated,
            endpoint_kind, proxy_url, proxy_status, is_proxy_rotated, cached_tokens, pii_redacted, api_key_id, audio_ms)
         VALUES (1, 'r', 't', 'p', 'm', 200, -1, NULL, NULL, NULL,
                 NULL, NULL, NULL, NULL, NULL, NULL, NULL, NULL,
                 0, 0, 0, 0, 0, '2026-01-01', NULL, NULL, NULL,
                 0, 0, 0, 'chat', NULL, NULL, 0, NULL, NULL, NULL, NULL)",
    )
    .unwrap();

    let result = conn.query_row("SELECT * FROM usage WHERE id = 1", [], map_usage_row);
    assert!(result.is_err(), "negative total_ms should fail");
}

#[test]
fn detail_paths_carry_labels_the_calculated_price_and_the_real_charge() {
    use super::detail::{detail_by_id, detail_by_trace_id};
    use openproxy_types::usage::ChargeState;

    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE accounts (
            id INTEGER PRIMARY KEY,
            label TEXT
        );
        CREATE TABLE combos (
            id INTEGER PRIMARY KEY,
            name TEXT
        );
        CREATE TABLE usage (
            id INTEGER PRIMARY KEY,
            request_id TEXT NOT NULL,
            trace_id TEXT NOT NULL,
            attempt INTEGER NOT NULL DEFAULT 1,
            provider_id TEXT NOT NULL,
            account_id INTEGER,
            combo_id INTEGER,
            combo_target_id INTEGER,
            model_row_id INTEGER,
            upstream_model_id TEXT NOT NULL,
            prompt_tokens INTEGER,
            completion_tokens INTEGER,
            connect_ms INTEGER,
            ttft_ms INTEGER,
            total_ms INTEGER NOT NULL,
            tokens_per_sec REAL,
            status_code INTEGER NOT NULL,
            error_msg TEXT,
            error_msg_redacted TEXT,
            race_total INTEGER NOT NULL DEFAULT 0,
            race_attempts INTEGER NOT NULL DEFAULT 0,
            race_lost INTEGER NOT NULL DEFAULT 0,
            api_key_id INTEGER,
            created_at TEXT NOT NULL,
            is_streaming INTEGER NOT NULL DEFAULT 0,
            stream_complete INTEGER NOT NULL DEFAULT 0,
            request_body_json TEXT,
            response_body_json TEXT,
            request_headers TEXT,
            response_headers TEXT,
            error_message TEXT,
            client_response INTEGER NOT NULL DEFAULT 0,
            prompt_tokens_estimated INTEGER NOT NULL DEFAULT 0,
            completion_tokens_estimated INTEGER NOT NULL DEFAULT 0,
            endpoint_kind TEXT NOT NULL DEFAULT 'chat',
            proxy_url TEXT,
            proxy_status TEXT,
            is_proxy_rotated INTEGER NOT NULL DEFAULT 0,
            pii_redacted TEXT,
            audio_ms INTEGER,
            cost_usd REAL,
            charged_units INTEGER,
            credits_debited INTEGER NOT NULL DEFAULT 0
        );
        INSERT INTO accounts (id, label) VALUES (205, 'My Custom Account Label');
        INSERT INTO combos (id, name) VALUES (7, 'My Combo Name');
        INSERT INTO usage (id, request_id, trace_id, attempt, provider_id, account_id, combo_id,
            upstream_model_id, status_code, total_ms, created_at, cost_usd, charged_units, credits_debited)
        VALUES (1, 'req_1', 'tr_1', 1, 'minimax', 205, 7, 'MiniMax-M3.1', 200, 150,
                '2026-09-27T10:00:00Z', 0.0146004, 14600, 1);
        INSERT INTO usage (id, request_id, trace_id, attempt, provider_id, account_id,
            upstream_model_id, status_code, total_ms, created_at)
        VALUES (2, 'req_2', 'tr_2', 1, 'minimax', NULL, 'MiniMax-M3.1', 200, 150,
                '2026-09-27T10:00:00Z');",
    )
    .unwrap();

    // Both detail paths must return the same projection: labels, the preserved
    // calculated price, and the durable charge evidence.
    let by_id = detail_by_id(&conn, 1).unwrap().expect("row 1 exists");
    let by_trace = detail_by_trace_id(&conn, "tr_1")
        .unwrap()
        .expect("trace tr_1 exists");
    for detail in [&by_id, &by_trace] {
        assert_eq!(detail.account_id.map(|a| a.0), Some(205));
        assert_eq!(
            detail.account_label.as_deref(),
            Some("My Custom Account Label")
        );
        assert_eq!(detail.combo_name.as_deref(), Some("My Combo Name"));
        // The calculated price is preserved untouched next to the charge.
        assert_eq!(detail.cost_usd, Some(0.0146004));
        assert_eq!(detail.charged_units, Some(14_600));
        assert!(detail.credits_debited);
        assert_eq!(detail.charge_state(), ChargeState::Charged);
    }

    let detail2 = detail_by_id(&conn, 2).unwrap().expect("row 2 exists");
    assert_eq!(detail2.account_id, None);
    assert_eq!(detail2.account_label, None);
    assert_eq!(detail2.combo_name, None);
    assert_eq!(detail2.charged_units, None);
    assert!(!detail2.credits_debited);
    assert_eq!(detail2.cost_usd, None);
    assert_eq!(detail2.charge_state(), ChargeState::NotCharged);
}

mod exclusions {
    use super::super::filter::{BuiltWhere, UsageFilter};

    #[test]
    fn built_where_writes_not_in_with_params() {
        let f = UsageFilter {
            exclude_models: vec!["m-a".into(), "m-b".into()],
            exclude_providers: vec!["p-x".into()],
            ..Default::default()
        };
        assert!(!f.is_empty());
        let w = BuiltWhere::from_filter(&f);
        assert!(w.sql.contains("upstream_model_id NOT IN (?, ?)"));
        assert!(w.sql.contains("provider_id NOT IN (?)"));
        assert_eq!(w.params.len(), 3);
    }

    #[test]
    fn built_where_empty_without_exclusions() {
        let f = UsageFilter::default();
        assert!(f.is_empty());
        let w = BuiltWhere::from_filter(&f);
        assert!(w.sql.is_empty());
        assert!(w.params.is_empty());
    }
}

/// unique_requests must count only requests with a successful row, and the
/// exclusion lists must drop models/providers from the aggregates.
#[test]
fn by_model_success_only_and_exclusions() {
    use crate::usage::analytics::aggregates::{by_model, summary};
    use crate::usage::analytics::filter::UsageFilter;

    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute_batch(TEST_USAGE_SCHEMA).unwrap();
    conn.execute_batch(
        "INSERT INTO usage (request_id, trace_id, provider_id, upstream_model_id, status_code, total_ms, created_at) VALUES
            ('r1', 't1', 'prov', 'm1', 200, 100, '2026-01-01 10:00:00'),
            ('r2', 't2', 'prov', 'm1', 500, 100, '2026-01-01 10:01:00'),
            ('r3', 't3', 'prov', 'm2', 200, 100, '2026-01-01 10:02:00');",
    )
    .unwrap();

    let s = summary(&conn, &UsageFilter::default()).unwrap();
    assert_eq!(s.unique_requests, 2); // r1 + r3
    assert_eq!(s.all_requests, 3);
    assert_eq!(s.failed_requests, 1); // r2

    let rows = by_model(&conn, &UsageFilter::default()).unwrap();
    assert_eq!(rows.len(), 2);
    let m1 = rows.iter().find(|r| r.upstream_model_id == "m1").unwrap();
    // r1 (success) + r2 (failure) -> only r1 counts as a successful request.
    assert_eq!(m1.unique_requests, 1);
    assert_eq!(m1.total_rows, 2);

    let rows = by_model(
        &conn,
        &UsageFilter {
            exclude_models: vec!["m2".into()],
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].upstream_model_id, "m1");
}

/// Public-scope sandbox (analytics-only keys): rows must project to the
/// public space - combo rows show the combo alias, direct rows the
/// whitelisted catalog entry. Upstream internals (internal provider of the
/// combo targets, non-whitelisted catalog providers) must never appear.
#[test]
fn public_scope_projects_combo_alias_and_whitelisted_catalog() {
    use crate::usage::analytics::aggregates::{by_model, by_provider, errors, summary};
    use crate::usage::analytics::filter::{PublicScope, UsageFilter};
    use openproxy_types::ids::ProviderId;

    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute_batch(TEST_USAGE_SCHEMA).unwrap();
    conn.execute_batch(
        "ALTER TABLE usage ADD COLUMN combo_id INTEGER;
         ALTER TABLE usage ADD COLUMN model_row_id INTEGER;
         CREATE TABLE combos (id INTEGER PRIMARY KEY, name TEXT NOT NULL, created_at TEXT);
         CREATE TABLE models (id INTEGER PRIMARY KEY, provider_id TEXT NOT NULL, model_id TEXT NOT NULL, created_at TEXT);
         INSERT INTO combos (id, name) VALUES (569, 'minmax');
         INSERT INTO models (id, provider_id, model_id) VALUES
             (10, 'secret-upstream', 'minimax/minimax-m3.1-flash'),
             (11, 'xkiro', 'xkiro/qwen/qwen3.8-max:free'),
             (12, 'not-allowed-prov', 'notallowed/model');
         INSERT INTO usage (request_id, trace_id, provider_id, upstream_model_id, status_code, total_ms, created_at, combo_id, model_row_id, api_key_id) VALUES
             ('c1', 't1', 'vercel-gateway', 'minimax/minimax-m3.1-flash', 200, 100, '2026-01-01 10:00:00', 569, 10, 42),
             ('c2', 't2', 'vercel-gateway', 'minimax/minimax-m3.1-flash', 500, 100, '2026-01-01 10:01:00', 569, 10, 42),
             ('d1', 't3', 'xkiro', 'xkiro/qwen/qwen3.8-max:free', 200, 100, '2026-01-01 10:02:00', -1, 11, 42),
             ('d2', 't4', 'not-allowed-prov', 'notallowed/model', 200, 100, '2026-01-01 10:03:00', -1, 12, 42);",
    )
    .unwrap();

    let scope = || PublicScope {
        excluded_public: vec![],
        allowed_providers: Some(vec!["xkiro".into()]),
        allowed_models: None,
    };

    // Summary: only c1, c2 (combo) and d1 (whitelisted direct) are visible.
    let s = summary(
        &conn,
        &UsageFilter {
            api_key_id: Some(openproxy_types::ids::ApiKeyId(42)),
            scope_public: Some(scope()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(s.all_requests, 3);
    assert_eq!(s.unique_requests, 2); // c1 + d1 (c2 failed)
    assert_eq!(s.failed_requests, 1);

    // by_model: combo rows collapse under the alias, direct rows under the
    // catalog model_id. Internal provider names never surface.
    let rows = by_model(
        &conn,
        &UsageFilter {
            api_key_id: Some(openproxy_types::ids::ApiKeyId(42)),
            scope_public: Some(scope()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(rows.len(), 2);
    let combo = rows
        .iter()
        .find(|r| r.upstream_model_id == "minmax")
        .unwrap();
    assert_eq!(combo.total_rows, 2);
    assert_eq!(combo.unique_requests, 1);
    assert_eq!(combo.provider_id, ProviderId::new("")); // combos hide the target provider
    let direct = rows
        .iter()
        .find(|r| r.upstream_model_id == "xkiro/qwen/qwen3.8-max:free")
        .unwrap();
    assert_eq!(direct.provider_id, ProviderId::new("xkiro")); // whitelisted catalog provider
    assert!(!rows.iter().any(|r| r.upstream_model_id.contains("minimax")));
    assert!(
        !rows
            .iter()
            .any(|r| r.provider_id == ProviderId::new("vercel-gateway"))
    );
    assert!(
        !rows
            .iter()
            .any(|r| r.provider_id == ProviderId::new("secret-upstream"))
    );
    assert!(
        !rows
            .iter()
            .any(|r| r.provider_id == ProviderId::new("not-allowed-prov"))
    );

    // by_provider: grouped by public name - no internal providers leak.
    let rows = by_provider(
        &conn,
        &UsageFilter {
            api_key_id: Some(openproxy_types::ids::ApiKeyId(42)),
            scope_public: Some(scope()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().any(|r| r.provider_id == "minmax"));
    assert!(
        rows.iter()
            .any(|r| r.provider_id == "xkiro/qwen/qwen3.8-max:free")
    );

    // Errors: row-level projection keeps the same masking.
    let rows = errors(
        &conn,
        &UsageFilter {
            api_key_id: Some(openproxy_types::ids::ApiKeyId(42)),
            scope_public: Some(scope()),
            ..Default::default()
        },
        50,
    )
    .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].upstream_model_id, "minmax");
    assert_eq!(rows[0].provider_id, ProviderId::new(""));

    // Public exclusions (ranking toggles) work on public names only.
    let rows = by_model(
        &conn,
        &UsageFilter {
            api_key_id: Some(openproxy_types::ids::ApiKeyId(42)),
            scope_public: Some(PublicScope {
                excluded_public: vec!["minmax".into()],
                ..scope()
            }),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].upstream_model_id, "xkiro/qwen/qwen3.8-max:free");
}

#[test]
fn reference_estimates_do_not_replace_reported_costs_or_leak_to_public_scope() {
    use super::{UsageFilter, filter::PublicScope, summary};
    use openproxy_types::ids::ProviderId;

    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute_batch(TEST_USAGE_SCHEMA).unwrap();
    conn.execute_batch(include_str!(
        "../../../../openproxy-db/migrations/000029_add_models_dev_sync.sql"
    ))
    .unwrap();
    conn.execute_batch(include_str!(
        "../../../../openproxy-db/migrations/000146_analytics_pricing_references.sql"
    ))
    .unwrap();
    conn.execute_batch(
        "ALTER TABLE usage ADD COLUMN combo_id INTEGER;
         ALTER TABLE usage ADD COLUMN model_row_id INTEGER;
         CREATE TABLE combos (id INTEGER PRIMARY KEY, name TEXT);
         CREATE TABLE models (id INTEGER PRIMARY KEY, provider_id TEXT, model_id TEXT);
         INSERT INTO models VALUES (1, 'route', 'preview');
         INSERT INTO model_capabilities_sync
             (provider_id, model_id, pricing_input_per_1m, pricing_output_per_1m, pricing_cached_per_1m)
         VALUES ('catalog', 'base', 2, 4, 0.5), ('catalog', 'free', 0, 0, NULL);
         INSERT INTO analytics_pricing_references VALUES
             ('route', 'preview', 'catalog', 'base', 'approximate'),
             ('route', 'promo', 'catalog', 'free', 'reference only'),
             ('route', 'stale', 'catalog', 'missing', 'catalog entry absent');
         INSERT INTO usage
             (request_id, trace_id, provider_id, upstream_model_id, status_code, total_ms,
              created_at, prompt_tokens, completion_tokens, cached_tokens, cost_usd,
              endpoint_kind, model_row_id, charged_units, credits_debited)
         VALUES
             ('r1', 't1', 'route', 'preview', 200, 1, '2026-01-01 00:00:00', 1000000, 500000, 500000, NULL, 'chat', 1, 17, 3),
             ('r2', 't2', 'route', 'preview', 200, 1, '2026-01-01 00:00:00', 1000000, 500000, 0, 0.0, 'chat', 1, 0, 0),
             ('r3', 't3', 'route', 'preview', 500, 1, '2026-01-01 00:00:00', 1000000, 500000, 0, NULL, 'chat', 1, 0, 0),
             ('r4', 't4', 'route', 'promo',   302, 1, '2026-01-01 00:00:00', 1000000, 0, NULL, NULL, 'chat', 1, 0, 0),
             ('r5', 't5', 'other', 'preview', 200, 1, '2026-01-01 00:00:00', 1000000, 0, NULL, NULL, 'chat', 1, 0, 0),
             ('r6', 't6', 'route', 'preview', 200, 1, '2026-01-01 00:00:00', 1000000, 0, NULL, 7.0, 'chat', 1, 7, 3),
             ('r7', 't7', 'route', 'preview', 200, 1, '2026-01-01 00:00:00', 1000000, 0, NULL, NULL, 'audio', 1, 0, 0),
             ('r8', 't8', 'route', 'stale',   200, 1, '2026-01-01 00:00:00', 1000000, 0, NULL, NULL, 'chat', 1, 0, 0);",
    )
    .unwrap();

    let operator = summary(&conn, &UsageFilter::default()).unwrap();
    assert_eq!(operator.rows_with_null_pricing, 5);
    assert_eq!(operator.total_cost_usd, 7.0);
    assert_eq!(operator.reference_cost_rows, 2);
    assert_eq!(operator.reference_cost_usd, 3.25);

    let filtered = summary(
        &conn,
        &UsageFilter {
            provider_id: Some(ProviderId::new("route")),
            model_id: Some("promo".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(filtered.rows_with_null_pricing, 1);
    assert_eq!(filtered.reference_cost_rows, 1);
    assert_eq!(filtered.reference_cost_usd, 0.0);

    let public = summary(
        &conn,
        &UsageFilter {
            scope_public: Some(PublicScope::default()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(public.rows_with_null_pricing, 5);
    assert_eq!(public.total_cost_usd, 7.0);
    assert_eq!(public.reference_cost_rows, 0);
    assert_eq!(public.reference_cost_usd, 0.0);

    let accounting: (Option<f64>, i64, i64) = conn
        .query_row(
            "SELECT cost_usd, charged_units, credits_debited FROM usage WHERE request_id = 'r1'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(accounting, (None, 17, 3));
}
