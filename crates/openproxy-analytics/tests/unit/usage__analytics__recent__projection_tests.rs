use super::*;
use openproxy_types::CoreError;

const EXPECTED_COLUMNS: [&str; 41] = [
    "id",
    "request_id",
    "trace_id",
    "provider_id",
    "upstream_model_id",
    "status_code",
    "total_ms",
    "prompt_tokens",
    "completion_tokens",
    "cost_usd",
    "connect_ms",
    "ttft_ms",
    "request_body_json",
    "response_body_json",
    "request_headers",
    "response_headers",
    "error_msg_redacted",
    "error_msg",
    "race_total",
    "race_attempts",
    "is_streaming",
    "stream_complete",
    "race_lost",
    "created_at",
    "stop_reason",
    "compression_savings_pct",
    "compression_techniques",
    "client_response",
    "prompt_tokens_estimated",
    "completion_tokens_estimated",
    "endpoint_kind",
    "proxy_url",
    "proxy_status",
    "is_proxy_rotated",
    "cached_tokens",
    "pii_redacted",
    "api_key_id",
    "audio_ms",
    "session_hash",
    // Durable charge evidence: the amount the debit actually moved and the
    // exactly-once marker. The dashboard's Cost column reads these, never
    // `cost_usd`.
    "charged_units",
    "credits_debited",
];

#[test]
fn test_projection_column_contract() {
    let conn = openproxy_db::testing::open_in_memory();
    let queries = [
        recent_usage_select!("WHERE id > ?1 ORDER BY id ASC LIMIT ?2"),
        recent_usage_select!("ORDER BY id DESC LIMIT ?1"),
        recent_usage_select_light!("WHERE id > ?1 ORDER BY id ASC LIMIT ?2"),
        recent_usage_select_light!("ORDER BY id DESC LIMIT ?1"),
        recent_usage_select_light!("WHERE id = ?1"),
    ];
    for sql in queries {
        let stmt = conn.prepare(sql).unwrap();
        assert_eq!(stmt.column_count(), 41);
        assert_eq!(stmt.column_names().collect::<Vec<_>>(), EXPECTED_COLUMNS);
    }
}

#[test]
fn test_recent_queries_ordering_and_equivalence() {
    let conn = openproxy_db::testing::open_in_memory();
    for id in [1i64, 2, 3] {
        conn.execute(
            "INSERT INTO api_keys (id, label, key_hash, key_prefix, created_at)
             VALUES (?1, ?2, ?3, ?4, '2026-10-01T00:00:00Z')",
            rusqlite::params![
                100 + id,
                format!("key-{id}"),
                format!("hash-{id}"),
                format!("prefix-{id}"),
            ],
        )
        .unwrap();
    }
    let insert_sql = "INSERT INTO usage (
        id, request_id, trace_id, provider_id, upstream_model_id, status_code, total_ms,
        prompt_tokens, completion_tokens, cost_usd, connect_ms, ttft_ms, request_body_json,
        response_body_json, request_headers, response_headers, error_msg_redacted, error_msg,
        race_total, race_attempts, is_streaming, stream_complete, race_lost, created_at,
        stop_reason, compression_savings_pct, compression_techniques, client_response,
        prompt_tokens_estimated, completion_tokens_estimated, endpoint_kind, proxy_url,
        proxy_status, is_proxy_rotated, cached_tokens, pii_redacted, api_key_id, audio_ms,
        charged_units, credits_debited
    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18,
              ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29, ?30, ?31, ?32, ?33, ?34, ?35, ?36, ?37, ?38,
              ?39, ?40)";

    for id in [3i64, 1, 2] {
        let headers = serde_json::json!({"h": id.to_string()}).to_string();
        conn.execute(
            insert_sql,
            rusqlite::params![
                id,
                format!("req-{id}"),
                format!("tr-{id}"),
                "test-provider",
                format!("model-{id}"),
                200i64,
                id * 100,
                Some(100i64),
                Some(50i64),
                Some(0.002f64),
                Some(10i64),
                Some(20i64),
                Some(r#"{"in":1}"#),
                Some(r#"{"out":2}"#),
                headers,
                headers,
                None::<String>,
                None::<String>,
                1i64,
                1i64,
                1i64,
                1i64,
                0i64,
                format!("2026-10-01T12:00:0{id}Z"),
                Some("stop"),
                Some(id as f64 * 10.0),
                Some("gzip"),
                1i64,
                0i64,
                0i64,
                "chat",
                None::<String>,
                None::<String>,
                0i64,
                Some(id * 10),
                Some("pii-ok"),
                Some(100 + id),
                None::<i64>,
                // id 2 carries a recorded charge (0.002 USD = 2000 micro-USD).
                if id == 2 { Some(2_000i64) } else { None::<i64> },
                i64::from(id == 2),
            ],
        )
        .unwrap();
    }

    let since1_lim1 = recent(&conn, 1, 1).unwrap();
    assert_eq!(since1_lim1.len(), 1);
    assert_eq!(since1_lim1[0].id.0, 2);

    let all_asc = recent(&conn, 0, 10).unwrap();
    let asc_ids: Vec<i64> = all_asc.iter().map(|r| r.id.0).collect();
    assert_eq!(asc_ids, vec![1, 2, 3]);

    let desc_lim2 = recent_desc(&conn, 2).unwrap();
    let desc_ids: Vec<i64> = desc_lim2.iter().map(|r| r.id.0).collect();
    assert_eq!(desc_ids, vec![3, 2]);

    let json_recent = serde_json::to_value(&all_asc[1]).unwrap();
    let json_desc = serde_json::to_value(&desc_lim2[1]).unwrap();
    assert_eq!(json_recent, json_desc);
    assert_eq!(
        all_asc[1].request_headers,
        Some(std::collections::BTreeMap::from([(
            "h".to_string(),
            "2".to_string()
        )]))
    );

    // Lightweight projections and broadcast lookup omit the 4 heavy JSON columns.
    let row_by_id2 = row_for_broadcast_by_id(&conn, 2)
        .unwrap()
        .expect("id 2 exists");
    let light_asc = recent_light(&conn, 0, 10).unwrap();
    let light_desc = recent_desc_light(&conn, 2).unwrap();
    let json_by_id = serde_json::to_value(&row_by_id2).unwrap();
    let json_light_asc = serde_json::to_value(&light_asc[1]).unwrap();
    let json_light_desc = serde_json::to_value(&light_desc[1]).unwrap();
    assert_eq!(json_by_id, json_light_asc);
    assert_eq!(json_by_id, json_light_desc);
    assert!(row_by_id2.request_body_json.is_none());
    assert!(row_by_id2.response_body_json.is_none());
    assert!(row_by_id2.request_headers.is_none());
    assert!(row_by_id2.response_headers.is_none());
    assert_eq!(row_by_id2.cached_tokens, Some(20));
    assert_eq!(row_by_id2.flags, 14);
    assert_eq!(row_by_id2.compression_savings_pct, Some(20.0));
    assert_eq!(row_by_id2.pii_redacted.as_deref(), Some("pii-ok"));
    assert_eq!(row_by_id2.api_key_id, Some(102));
    assert_eq!(row_by_id2.charged_units, Some(2_000));
    assert!(row_by_id2.credits_debited);
    assert_eq!(
        row_by_id2.charge_state(),
        openproxy_types::usage::ChargeState::Charged
    );
    // Rows with no recorded amount and no marker are "not charged", never a
    // price-derived guess.
    assert_eq!(all_asc[0].charged_units, None);
    assert!(!all_asc[0].credits_debited);
    assert_eq!(
        all_asc[0].charge_state(),
        openproxy_types::usage::ChargeState::NotCharged
    );

    assert!(row_for_broadcast_by_id(&conn, 999).unwrap().is_none());
    assert!(recent(&conn, 0, 0).unwrap().is_empty());
    assert!(recent_desc(&conn, 0).unwrap().is_empty());
    assert!(recent_light(&conn, 0, 0).unwrap().is_empty());
    assert!(recent_desc_light(&conn, 0).unwrap().is_empty());
}

#[test]
fn test_missing_table_error_contract() {
    let empty_conn = rusqlite::Connection::open_in_memory().unwrap();

    for error in [
        recent(&empty_conn, 0, 10).unwrap_err(),
        recent_desc(&empty_conn, 10).unwrap_err(),
        recent_light(&empty_conn, 0, 10).unwrap_err(),
        recent_desc_light(&empty_conn, 10).unwrap_err(),
        row_for_broadcast_by_id(&empty_conn, 1).unwrap_err(),
    ] {
        let CoreError::Database { message, source } = error else {
            panic!("expected CoreError::Database, got {error:?}");
        };
        let source = source.expect("original SQL source");
        let sqlite = source.downcast_ref::<rusqlite::Error>().unwrap();
        assert_eq!(message, sqlite.to_string());
    }
}
