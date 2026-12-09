//! Recent usage queries and mapper for live feed and long polling.

use openproxy_types::Result;
use openproxy_types::ids::{ProviderId, UsageId};
use openproxy_types::usage::RecentUsageRow;
use rusqlite::{Connection, Row, params};

use super::filter::{
    UsageFlagBits, collect_rows, get_non_neg_i64, get_status_code_u16, pack_usage_flags,
    parse_opt_json,
};

/// Map a rusqlite Row to `RecentUsageRow`. Reads columns sequentially from
/// col_idx 0. Used by `recent()`, `recent_desc()`, `recent_light()`,
/// `recent_desc_light()`, and `row_for_broadcast_by_id()`.
pub(crate) fn map_usage_row(row: &Row<'_>) -> rusqlite::Result<RecentUsageRow> {
    let id: i64 = row.get(0)?;
    let request_id: String = row.get(1)?;
    let trace_id: String = row.get(2)?;
    let provider_id: String = row.get(3)?;
    let upstream_model_id: String = row.get(4)?;
    let status_code = get_status_code_u16(row, 5)?;
    let total_ms = get_non_neg_i64(row, 6, "total_ms")?;
    let prompt_tokens: Option<i64> = row.get(7)?;
    let completion_tokens: Option<i64> = row.get(8)?;
    let cost_usd: Option<f64> = row.get(9)?;
    let connect_ms: Option<i64> = row.get(10)?;
    let ttft_ms: Option<i64> = row.get(11)?;
    let request_body_json: Option<serde_json::Value> = parse_opt_json(row, 12)?;
    let response_body_json: Option<serde_json::Value> = parse_opt_json(row, 13)?;
    let request_headers = parse_opt_json(row, 14)?;
    let response_headers = parse_opt_json(row, 15)?;
    let error_msg_redacted: Option<String> = row.get(16)?;
    let error_msg: Option<String> = row.get(17)?;
    let race_total: i64 = row.get(18)?;
    let race_attempts: i64 = row.get(19)?;
    let is_streaming: i64 = row.get(20)?;
    let stream_complete: i64 = row.get(21)?;
    let race_lost: i64 = row.get(22)?;
    let created_at: String = row.get(23)?;
    let stop_reason: Option<String> = row.get(24)?;
    let compression_savings_pct: Option<f64> = row.get(25)?;
    let compression_techniques: Option<String> = row.get(26)?;
    let client_response: i64 = row.get(27)?;
    let prompt_tokens_estimated: i64 = row.get(28)?;
    let completion_tokens_estimated: i64 = row.get(29)?;
    let endpoint_kind = row.get_ref(30)?.as_str()?.parse().unwrap_or_default();
    let proxy_url: Option<String> = row.get(31)?;
    let proxy_status: Option<String> = row.get(32)?;
    let is_proxy_rotated: i64 = row.get(33)?;
    let cached_tokens: Option<i64> = row.get(34)?;
    let pii_redacted: Option<String> = row.get(35)?;
    let api_key_id: Option<i64> = row.get(36)?;
    let audio_ms: Option<i64> = row.get(37)?;
    let session_hash: Option<i64> = row.get(38)?;
    // Durable charge evidence (see `openproxy_types::usage::ChargeState`).
    let charged_units: Option<i64> = row.get(39)?;
    let credits_debited: i64 = row.get(40)?;
    let error_message = error_msg_redacted.or(error_msg);
    let prompt_tokens = prompt_tokens.and_then(|v| u32::try_from(v).ok());
    let completion_tokens = completion_tokens.and_then(|v| u32::try_from(v).ok());
    let race_total_u8 = u8::try_from(race_total).ok();
    let race_attempts_u8 = u8::try_from(race_attempts).ok();
    let flags = pack_usage_flags(
        UsageFlagBits::empty()
            .with_race_lost(race_lost != 0)
            .with_is_streaming(is_streaming != 0)
            .with_stream_complete(stream_complete != 0)
            .with_client_response(client_response != 0)
            .with_prompt_estimated(prompt_tokens_estimated != 0)
            .with_completion_estimated(completion_tokens_estimated != 0)
            .with_proxy_rotated(is_proxy_rotated != 0),
    );
    let cached_tokens = cached_tokens.and_then(|v| u32::try_from(v).ok());
    Ok(RecentUsageRow {
        id: UsageId(id),
        request_id,
        trace_id,
        provider_id: ProviderId::new(provider_id),
        upstream_model_id,
        status_code,
        total_ms: total_ms as u64,
        prompt_tokens,
        completion_tokens,
        cached_tokens,
        cost_usd,
        connect_ms: connect_ms.map(|v| v as u64),
        ttft_ms: ttft_ms.map(|v| v as u64),
        request_body_json,
        response_body_json,
        request_headers,
        response_headers,
        error_message,
        race_total: race_total_u8,
        race_attempts: race_attempts_u8,
        stop_reason,
        compression_savings_pct,
        compression_techniques,
        pii_redacted,
        proxy_url,
        proxy_status,
        endpoint_kind,
        created_at,
        flags,
        api_key_id,
        audio_ms: audio_ms.and_then(|v| u32::try_from(v).ok()),
        session_hash: session_hash.map(|v| v as u64),
        charged_units,
        credits_debited: credits_debited != 0,
    })
}

openproxy_db::def_table_select!(
    recent_usage_select,
    "usage",
    "id, request_id, trace_id, provider_id, upstream_model_id, \
     status_code, total_ms, prompt_tokens, completion_tokens, \
     cost_usd, connect_ms, ttft_ms, request_body_json, response_body_json, \
     request_headers, response_headers, error_msg_redacted, error_msg, \
     race_total, race_attempts, is_streaming, stream_complete, \
     race_lost, created_at, stop_reason, \
     compression_savings_pct, compression_techniques, \
     client_response, prompt_tokens_estimated, completion_tokens_estimated, \
     endpoint_kind, proxy_url, proxy_status, is_proxy_rotated, cached_tokens, pii_redacted, \
     api_key_id, audio_ms, session_hash, charged_units, credits_debited",
);

openproxy_db::def_table_select!(
    recent_usage_select_light,
    "usage",
    "id, request_id, trace_id, provider_id, upstream_model_id, \
     status_code, total_ms, prompt_tokens, completion_tokens, \
     cost_usd, connect_ms, ttft_ms, NULL AS request_body_json, NULL AS response_body_json, \
     NULL AS request_headers, NULL AS response_headers, error_msg_redacted, error_msg, \
     race_total, race_attempts, is_streaming, stream_complete, \
     race_lost, created_at, stop_reason, \
     compression_savings_pct, compression_techniques, \
     client_response, prompt_tokens_estimated, completion_tokens_estimated, \
     endpoint_kind, proxy_url, proxy_status, is_proxy_rotated, cached_tokens, pii_redacted, \
     api_key_id, audio_ms, session_hash, charged_units, credits_debited",
);

pub fn recent(conn: &Connection, since_id: i64, limit: u32) -> Result<Vec<RecentUsageRow>> {
    let limit_param: i64 = i64::from(limit);
    let mut stmt = conn
        .prepare_cached(recent_usage_select!(
            "WHERE id > ?1 ORDER BY id ASC LIMIT ?2"
        ))
        .map_err(openproxy_db::error::map_db_error)?;

    let rows = stmt
        .query_map(params![since_id, limit_param], map_usage_row)
        .map_err(openproxy_db::error::map_db_error)?;

    collect_rows(rows, "recent")
}

pub fn recent_desc(conn: &Connection, limit: u32) -> Result<Vec<RecentUsageRow>> {
    let limit_param: i64 = i64::from(limit);
    let mut stmt = conn
        .prepare_cached(recent_usage_select!("ORDER BY id DESC LIMIT ?1"))
        .map_err(openproxy_db::error::map_db_error)?;

    let rows = stmt
        .query_map(params![limit_param], map_usage_row)
        .map_err(openproxy_db::error::map_db_error)?;

    collect_rows(rows, "recent_desc")
}

/// Lightweight variant of [`recent`] that projects `NULL` for the four heavy
/// payload/header JSON columns (`request_body_json`, `response_body_json`,
/// `request_headers`, `response_headers`), avoiding multi-MB reads and parsing.
pub fn recent_light(conn: &Connection, since_id: i64, limit: u32) -> Result<Vec<RecentUsageRow>> {
    let limit_param: i64 = i64::from(limit);
    let mut stmt = conn
        .prepare_cached(recent_usage_select_light!(
            "WHERE id > ?1 ORDER BY id ASC LIMIT ?2"
        ))
        .map_err(openproxy_db::error::map_db_error)?;

    let rows = stmt
        .query_map(params![since_id, limit_param], map_usage_row)
        .map_err(openproxy_db::error::map_db_error)?;

    collect_rows(rows, "recent_light")
}

/// Lightweight variant of [`recent_desc`] that projects `NULL` for the four
/// heavy payload/header JSON columns (`request_body_json`,
/// `response_body_json`, `request_headers`, `response_headers`), avoiding
/// multi-MB reads and parsing.
pub fn recent_desc_light(conn: &Connection, limit: u32) -> Result<Vec<RecentUsageRow>> {
    let limit_param: i64 = i64::from(limit);
    let mut stmt = conn
        .prepare_cached(recent_usage_select_light!("ORDER BY id DESC LIMIT ?1"))
        .map_err(openproxy_db::error::map_db_error)?;

    let rows = stmt
        .query_map(params![limit_param], map_usage_row)
        .map_err(openproxy_db::error::map_db_error)?;

    collect_rows(rows, "recent_desc_light")
}

pub fn row_for_broadcast_by_id(conn: &Connection, id: i64) -> Result<Option<RecentUsageRow>> {
    let mut stmt = conn
        .prepare_cached(recent_usage_select_light!("WHERE id = ?1"))
        .map_err(openproxy_db::error::map_db_error)?;

    let mut rows = stmt
        .query_map(params![id], map_usage_row)
        .map_err(openproxy_db::error::map_db_error)?;

    match rows.next() {
        Some(Ok(row)) => Ok(Some(row)),
        Some(Err(e)) => Err(openproxy_db::error::map_db_error(e)),
        None => Ok(None),
    }
}

#[cfg(test)]
#[path = "../../../tests/unit/usage__analytics__recent__projection_tests.rs"]
mod projection_tests;
