//! Offline pricing backfill for historical `usage` rows.

use crate::pricing;
use rusqlite::{Connection, params};

const BILLABLE_STATUS_SQL: &str =
    "AND ((status_code >= 200 AND status_code < 400) OR status_code = 499)";

const TOKEN_BACKFILL_COST_EXPR: &str = "((COALESCE(?1, 0.0) * MAX(0, COALESCE(prompt_tokens, 0) - CASE WHEN status_code = 499 THEN 0 ELSE MAX(0, MIN(COALESCE(prompt_tokens, 0), COALESCE(cached_tokens, 0))) END) \
     + COALESCE(?3, ?1, 0.0) * CASE WHEN status_code = 499 THEN 0 ELSE MAX(0, MIN(COALESCE(prompt_tokens, 0), COALESCE(cached_tokens, 0))) END) / 1000000.0) \
     + (COALESCE(?2, 0.0) * COALESCE(completion_tokens, 0) / 1000000.0)";

const PRICED_COMBO_COND: &str = "(pricing_input_per_1m IS NOT NULL \
     AND pricing_output_per_1m IS NOT NULL) OR pricing_schedule IS NOT NULL";

// Rows that ran through a priced combo are billed by the combo pass; the
// model fallback must never overwrite them with the target model's rate.
const NOT_A_PRICED_COMBO: &str = "AND (combo_id IS NULL OR combo_id NOT IN \
     (SELECT id FROM combos WHERE (pricing_input_per_1m IS NOT NULL \
        AND pricing_output_per_1m IS NOT NULL) OR pricing_schedule IS NOT NULL))";

enum BackfillScope<'a> {
    Model {
        provider_id: &'a str,
        upstream_model_id: &'a str,
    },
    Combo(i64),
}

fn execute_priced_usage_update(
    conn: &Connection,
    scope: BackfillScope<'_>,
    price: pricing::Price,
) -> openproxy_types::Result<usize> {
    let is_audio = price.kind == pricing::PriceKind::Audio;
    let (set_expr, metric_cond, base_params): (&str, &str, Vec<rusqlite::types::Value>) =
        if is_audio {
            let per_hour = price.audio_per_hour.unwrap_or(price.input_per_1m);
            (
                "(?1 * audio_ms / 3600000.0)",
                "audio_ms > 0",
                vec![rusqlite::types::Value::Real(per_hour)],
            )
        } else {
            (
                TOKEN_BACKFILL_COST_EXPR,
                "(prompt_tokens > 0 OR completion_tokens > 0)",
                vec![
                    rusqlite::types::Value::Real(price.input_per_1m),
                    rusqlite::types::Value::Real(price.output_per_1m),
                    price
                        .cached_per_1m
                        .map_or(rusqlite::types::Value::Null, rusqlite::types::Value::Real),
                ],
            )
        };
    let next_idx = base_params.len() + 1;
    let mut all_params = base_params;
    let (scope_where, extra_guard) = match scope {
        BackfillScope::Model {
            provider_id,
            upstream_model_id,
        } => {
            all_params.push(rusqlite::types::Value::Text(provider_id.to_string()));
            all_params.push(rusqlite::types::Value::Text(upstream_model_id.to_string()));
            (
                format!(
                    "provider_id = ?{next_idx} AND upstream_model_id = ?{}",
                    next_idx + 1
                ),
                NOT_A_PRICED_COMBO,
            )
        }
        BackfillScope::Combo(combo_id) => {
            all_params.push(rusqlite::types::Value::Integer(combo_id));
            (format!("combo_id = ?{next_idx}"), "")
        }
    };
    let cost_cond = if price.is_zero() {
        "cost_usd IS NULL"
    } else {
        "(cost_usd = 0.0 OR cost_usd IS NULL)"
    };
    let sql = format!(
        "UPDATE usage SET cost_usd = {set_expr} \
         WHERE {scope_where} AND {metric_cond} \
           AND {cost_cond} \
           {BILLABLE_STATUS_SQL} {extra_guard}"
    );
    conn.execute(&sql, rusqlite::params_from_iter(all_params))
        .map_err(crate::error::map_db_error)
}

fn update_backfill_price(
    conn: &Connection,
    provider_id: &str,
    upstream_model_id: &str,
    price: Option<pricing::Price>,
) -> openproxy_types::Result<usize> {
    match price {
        Some(p) => execute_priced_usage_update(
            conn,
            BackfillScope::Model {
                provider_id,
                upstream_model_id,
            },
            p,
        ),
        None => conn
            .execute(
                &format!(
                    "UPDATE usage \
                     SET cost_usd = NULL \
                     WHERE provider_id = ?1 AND upstream_model_id = ?2 \
                       AND (prompt_tokens > 0 OR completion_tokens > 0) AND cost_usd = 0.0 \
                       {BILLABLE_STATUS_SQL} {NOT_A_PRICED_COMBO}"
                ),
                params![provider_id, upstream_model_id],
            )
            .map_err(crate::error::map_db_error),
    }
}

/// Backfill rows routed through a combo that carries its own price.
fn update_backfill_combo_price(
    conn: &Connection,
    combo_id: i64,
    price: pricing::Price,
) -> openproxy_types::Result<usize> {
    execute_priced_usage_update(conn, BackfillScope::Combo(combo_id), price)
}

type ScheduledUsageRow = (
    i64,
    Option<String>,
    Option<u32>,
    Option<u32>,
    Option<u32>,
    u16,
);

const SCHEDULED_COMBO_PAGE_SIZE: usize = 1000;

const SCHEDULED_COMBO_PAGE_SQL: &str = "SELECT id, created_at, prompt_tokens, completion_tokens, cached_tokens, status_code \
     FROM usage \
     WHERE combo_id = ?1 AND id > ?2 AND (prompt_tokens > 0 OR completion_tokens > 0) \
       AND (cost_usd = 0.0 OR cost_usd IS NULL) \
       AND ((status_code >= 200 AND status_code < 400) OR status_code = 499) \
     ORDER BY id ASC LIMIT 1000";

const UPDATE_USAGE_COST_SQL: &str = "UPDATE usage SET cost_usd = ?1 WHERE id = ?2";

fn backfill_scheduled_combo(conn: &Connection, combo_id: i64) -> openproxy_types::Result<usize> {
    let mut updated = 0usize;
    let mut last_id = 0i64;
    let mut page: Vec<ScheduledUsageRow> = Vec::with_capacity(SCHEDULED_COMBO_PAGE_SIZE);

    loop {
        page.clear();
        {
            let mut stmt = conn
                .prepare_cached(SCHEDULED_COMBO_PAGE_SQL)
                .map_err(crate::error::map_db_error)?;
            let mapped = stmt
                .query_map(params![combo_id, last_id], |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                    ))
                })
                .map_err(crate::error::map_db_error)?;
            for row in mapped.flatten() {
                page.push(row);
            }
        }
        if page.is_empty() {
            break;
        }
        if let Some(&(tail_id, ..)) = page.last() {
            last_id = tail_id;
        }
        let batch_updated = crate::immediate_transaction(conn, |tx| {
            let mut batch_count = 0usize;
            for (
                usage_id,
                created_at,
                prompt_tokens,
                completion_tokens,
                cached_tokens,
                status_code,
            ) in &page
            {
                let billed_at = created_at
                    .as_deref()
                    .and_then(pricing::parse_usage_timestamp);
                let Some(price) =
                    pricing::lookup_for_usage_at(tx, "", "", Some(combo_id), billed_at)
                else {
                    continue;
                };
                let eff_cached = if *status_code == 499 {
                    None
                } else {
                    *cached_tokens
                };
                let Some(cost) = pricing::compute_cost_opt_with_cache(
                    Some(price),
                    prompt_tokens.unwrap_or(0),
                    completion_tokens.unwrap_or(0),
                    eff_cached,
                ) else {
                    continue;
                };
                let mut update_stmt = tx
                    .prepare_cached(UPDATE_USAGE_COST_SQL)
                    .map_err(crate::error::map_db_error)?;
                update_stmt
                    .execute(params![cost, usage_id])
                    .map_err(crate::error::map_db_error)?;
                batch_count += 1;
            }
            Ok(batch_count)
        })?;
        updated += batch_updated;
        if page.len() < SCHEDULED_COMBO_PAGE_SIZE {
            break;
        }
    }
    Ok(updated)
}

pub fn backfill_usage_pricing(conn: &Connection) -> openproxy_types::Result<usize> {
    let combo_prices: Vec<(i64, Option<pricing::Price>, bool)> = {
        let mut stmt = conn
            .prepare(&format!(
                "SELECT id, pricing_input_per_1m, pricing_output_per_1m, pricing_cached_per_1m, pricing_schedule \
                 FROM combos \
                 WHERE {PRICED_COMBO_COND}"
            ))
            .map_err(crate::error::map_db_error)?;
        let rows = stmt
            .query_map([], |r| {
                let input: Option<f64> = r.get(1)?;
                let output: Option<f64> = r.get(2)?;
                let cached: Option<f64> = r.get(3)?;
                let scheduled: Option<String> = r.get(4)?;
                let flat = match (input, output) {
                    (Some(input_per_1m), Some(output_per_1m)) => Some(pricing::Price {
                        input_per_1m,
                        output_per_1m,
                        cached_per_1m: cached,
                        ..Default::default()
                    }),
                    _ => None,
                };
                Ok((r.get::<_, i64>(0)?, flat, scheduled.is_some()))
            })
            .map_err(crate::error::map_db_error)?;
        rows.filter_map(std::result::Result::ok).collect()
    };
    let mut total_updated = 0;
    for (combo_id, flat, scheduled) in combo_prices {
        if scheduled {
            total_updated += backfill_scheduled_combo(conn, combo_id)?;
        } else if let Some(price) = flat {
            total_updated += update_backfill_combo_price(conn, combo_id, price)?;
        }
    }

    let mut stmt = conn
        .prepare(&format!(
            "SELECT DISTINCT provider_id, upstream_model_id \
             FROM usage \
             WHERE (prompt_tokens > 0 OR completion_tokens > 0 OR audio_ms > 0) \
               AND (cost_usd = 0.0 OR cost_usd IS NULL) \
               {BILLABLE_STATUS_SQL} \
               {NOT_A_PRICED_COMBO}"
        ))
        .map_err(crate::error::map_db_error)?;

    let pairs: Vec<(String, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(crate::error::map_db_error)?
        .filter_map(std::result::Result::ok)
        .collect();

    for (provider_id, upstream_model_id) in pairs {
        let price = pricing::lookup_with_db(conn, &provider_id, &upstream_model_id);
        total_updated += update_backfill_price(conn, &provider_id, &upstream_model_id, price)?;
    }
    total_updated += backfill_rollup_table(conn, "usage_daily_rollups")?;
    total_updated += backfill_rollup_table(conn, "usage_monthly_rollups")?;
    Ok(total_updated)
}

const ROLLUP_NOT_A_PRICED_COMBO: &str = "AND (combo_id = 0 OR combo_id NOT IN \
     (SELECT id FROM combos WHERE (pricing_input_per_1m IS NOT NULL \
        AND pricing_output_per_1m IS NOT NULL) OR pricing_schedule IS NOT NULL))";

const ROLLUP_COST_MICROS_EXPR: &str = "CAST(ROUND(\
     ((COALESCE(?1, 0.0) * MAX(0, prompt_tokens - MAX(0, MIN(prompt_tokens, cached_tokens))) \
       + COALESCE(?3, ?1, 0.0) * MAX(0, MIN(prompt_tokens, cached_tokens))) \
      + (COALESCE(?2, 0.0) * completion_tokens))\
     ) AS INTEGER)";

fn backfill_rollup_table(conn: &Connection, table: &str) -> openproxy_types::Result<usize> {
    let mut stmt = conn
        .prepare(&format!(
            "SELECT DISTINCT r.provider_sym, dp.val, r.model_sym, dm.val \
             FROM {table} r \
             JOIN analytics_dim_dict dp ON dp.id = r.provider_sym \
             JOIN analytics_dim_dict dm ON dm.id = r.model_sym \
             WHERE (r.rows_with_null_pricing > 0 \
                    OR (r.cost_micros = 0 AND (r.prompt_tokens > 0 OR r.completion_tokens > 0))) \
               {ROLLUP_NOT_A_PRICED_COMBO}"
        ))
        .map_err(crate::error::map_db_error)?;

    let pairs: Vec<(i64, String, i64, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
        .map_err(crate::error::map_db_error)?
        .filter_map(std::result::Result::ok)
        .collect();

    let mut total_updated = 0;
    for (provider_sym, provider_id, model_sym, upstream_model_id) in pairs {
        let Some(price) = pricing::lookup_with_db(conn, &provider_id, &upstream_model_id) else {
            continue;
        };
        if price.kind == pricing::PriceKind::Audio {
            continue;
        }
        let updated = if price.is_zero() {
            conn.execute(
                &format!(
                    "UPDATE {table} \
                     SET rows_with_null_pricing = 0 \
                     WHERE provider_sym = ?1 AND model_sym = ?2 \
                       AND rows_with_null_pricing > 0 \
                       {ROLLUP_NOT_A_PRICED_COMBO}"
                ),
                params![provider_sym, model_sym],
            )
            .map_err(crate::error::map_db_error)?
        } else {
            conn.execute(
                &format!(
                    "UPDATE {table} \
                     SET cost_micros = {ROLLUP_COST_MICROS_EXPR}, \
                         rows_with_null_pricing = 0 \
                     WHERE provider_sym = ?4 AND model_sym = ?5 \
                       AND (rows_with_null_pricing > 0 \
                            OR (cost_micros = 0 AND (prompt_tokens > 0 OR completion_tokens > 0))) \
                       {ROLLUP_NOT_A_PRICED_COMBO}"
                ),
                params![
                    price.input_per_1m,
                    price.output_per_1m,
                    price.cached_per_1m,
                    provider_sym,
                    model_sym
                ],
            )
            .map_err(crate::error::map_db_error)?
        };
        total_updated += updated;
    }
    Ok(total_updated)
}
