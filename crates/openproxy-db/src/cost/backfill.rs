//! Offline pricing backfill for historical `usage` rows.

use crate::pricing;
use rusqlite::{Connection, params};

const BILLABLE_STATUS_SQL: &str =
    "AND ((status_code >= 200 AND status_code < 400) OR status_code = 499)";

const TOKEN_BACKFILL_COST_EXPR: &str = "((COALESCE(?1, 0.0) * MAX(0, COALESCE(prompt_tokens, 0) - CASE WHEN status_code = 499 THEN 0 ELSE MAX(0, MIN(COALESCE(prompt_tokens, 0), COALESCE(cached_tokens, 0))) END) \
     + COALESCE(?3, ?1, 0.0) * CASE WHEN status_code = 499 THEN 0 ELSE MAX(0, MIN(COALESCE(prompt_tokens, 0), COALESCE(cached_tokens, 0))) END) / 1000000.0) \
     + (COALESCE(?2, 0.0) * COALESCE(completion_tokens, 0) / 1000000.0)";

fn update_backfill_price(
    conn: &Connection,
    provider_id: &str,
    upstream_model_id: &str,
    price: Option<pricing::Price>,
) -> openproxy_types::Result<usize> {
    use pricing::PriceKind;
    // Rows that ran through a priced combo are billed by the combo pass; the
    // model fallback must never overwrite them with the target model's rate.
    const NOT_A_PRICED_COMBO: &str = "AND (combo_id IS NULL OR combo_id NOT IN \
         (SELECT id FROM combos WHERE (pricing_input_per_1m IS NOT NULL \
            AND pricing_output_per_1m IS NOT NULL) OR pricing_schedule IS NOT NULL))";
    match price {
        Some(p) if p.kind == PriceKind::Audio => {
            let per_hour = p.audio_per_hour.unwrap_or(p.input_per_1m);
            conn.execute(
                &format!(
                    "UPDATE usage \
                     SET cost_usd = (?1 * audio_ms / 3600000.0) \
                     WHERE provider_id = ?2 AND upstream_model_id = ?3 \
                       AND audio_ms > 0 AND (cost_usd = 0.0 OR cost_usd IS NULL) \
                       {BILLABLE_STATUS_SQL} {NOT_A_PRICED_COMBO}"
                ),
                params![per_hour, provider_id, upstream_model_id],
            )
            .map_err(crate::error::map_db_error)
        }
        Some(p) => conn
            .execute(
                &format!(
                    "UPDATE usage \
                     SET cost_usd = {TOKEN_BACKFILL_COST_EXPR} \
                     WHERE provider_id = ?4 AND upstream_model_id = ?5 \
                       AND (prompt_tokens > 0 OR completion_tokens > 0) AND (cost_usd = 0.0 OR cost_usd IS NULL) \
                       {BILLABLE_STATUS_SQL} {NOT_A_PRICED_COMBO}"
                ),
                params![
                    p.input_per_1m,
                    p.output_per_1m,
                    p.cached_per_1m,
                    provider_id,
                    upstream_model_id
                ],
            )
            .map_err(crate::error::map_db_error),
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
    if price.kind == pricing::PriceKind::Audio {
        let per_hour = price.audio_per_hour.unwrap_or(price.input_per_1m);
        return conn
            .execute(
                &format!(
                    "UPDATE usage SET cost_usd = (?1 * audio_ms / 3600000.0) \
                     WHERE combo_id = ?2 AND audio_ms > 0 \
                       AND (cost_usd = 0.0 OR cost_usd IS NULL) {BILLABLE_STATUS_SQL}"
                ),
                params![per_hour, combo_id],
            )
            .map_err(crate::error::map_db_error);
    }
    conn.execute(
        &format!(
            "UPDATE usage \
             SET cost_usd = {TOKEN_BACKFILL_COST_EXPR} \
             WHERE combo_id = ?4 AND (prompt_tokens > 0 OR completion_tokens > 0) \
               AND (cost_usd = 0.0 OR cost_usd IS NULL) {BILLABLE_STATUS_SQL}"
        ),
        params![
            price.input_per_1m,
            price.output_per_1m,
            price.cached_per_1m,
            combo_id
        ],
    )
    .map_err(crate::error::map_db_error)
}

type ScheduledUsageRow = (
    i64,
    Option<String>,
    Option<u32>,
    Option<u32>,
    Option<u32>,
    u16,
);

fn backfill_scheduled_combo(conn: &Connection, combo_id: i64) -> openproxy_types::Result<usize> {
    let rows: Vec<ScheduledUsageRow> = {
        let mut stmt = conn
            .prepare(&format!(
                "SELECT id, created_at, prompt_tokens, completion_tokens, cached_tokens, status_code \
                 FROM usage \
                 WHERE combo_id = ?1 AND (prompt_tokens > 0 OR completion_tokens > 0) \
                   AND (cost_usd = 0.0 OR cost_usd IS NULL) {BILLABLE_STATUS_SQL}"
            ))
            .map_err(crate::error::map_db_error)?;
        let mapped = stmt
            .query_map(params![combo_id], |r| {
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
        mapped.filter_map(std::result::Result::ok).collect()
    };
    let mut updated = 0;
    for (usage_id, created_at, prompt_tokens, completion_tokens, cached_tokens, status_code) in rows
    {
        let billed_at = created_at
            .as_deref()
            .and_then(pricing::parse_usage_timestamp);
        let Some(price) = pricing::lookup_for_usage_at(conn, "", "", Some(combo_id), billed_at)
        else {
            continue;
        };
        let eff_cached = if status_code == 499 {
            None
        } else {
            cached_tokens
        };
        let Some(cost) = pricing::compute_cost_opt_with_cache(
            Some(price),
            prompt_tokens.unwrap_or(0),
            completion_tokens.unwrap_or(0),
            eff_cached,
        ) else {
            continue;
        };
        conn.execute(
            "UPDATE usage SET cost_usd = ?1 WHERE id = ?2",
            params![cost, usage_id],
        )
        .map_err(crate::error::map_db_error)?;
        updated += 1;
    }
    Ok(updated)
}

pub fn backfill_usage_pricing(conn: &Connection) -> openproxy_types::Result<usize> {
    let combo_prices: Vec<(i64, Option<pricing::Price>, bool)> = {
        let mut stmt = conn
            .prepare(
                "SELECT id, pricing_input_per_1m, pricing_output_per_1m, pricing_cached_per_1m, pricing_schedule \
                 FROM combos \
                 WHERE (pricing_input_per_1m IS NOT NULL \
                        AND pricing_output_per_1m IS NOT NULL) \
                    OR pricing_schedule IS NOT NULL",
            )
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
               AND (combo_id IS NULL OR combo_id NOT IN \
                    (SELECT id FROM combos WHERE (pricing_input_per_1m IS NOT NULL \
                       AND pricing_output_per_1m IS NOT NULL) OR pricing_schedule IS NOT NULL))"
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
    Ok(total_updated)
}
