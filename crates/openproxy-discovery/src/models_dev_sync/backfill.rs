//! Backfill of normalized model IDs and usage cost recomputations.

use crate::error::Result;
use rusqlite::Connection;

fn fetch_unnormalized_rows(conn: &Connection, table: &str) -> Result<Vec<(String, String)>> {
    let sql = match table {
        "models" => "SELECT provider_id, model_id FROM models WHERE model_id_normalized IS NULL",
        "model_capabilities_sync" => {
            "SELECT provider_id, model_id FROM model_capabilities_sync WHERE model_id_normalized IS NULL"
        }
        _ => unreachable!("invalid table"),
    };
    let mut stmt = conn
        .prepare(sql)
        .map_err(openproxy_db::error::map_db_error)?;
    let rows = stmt
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(openproxy_db::error::map_db_error)?;
    Ok(rows.filter_map(std::result::Result::ok).collect())
}

fn backfill_table_normalized(
    conn: &Connection,
    table: &str,
    rows: &[(String, String)],
) -> Result<usize> {
    if rows.is_empty() {
        return Ok(0);
    }
    let mut total = 0;
    for chunk in rows.chunks(900 / 3) {
        let vals = openproxy_db::batch::values_placeholders(chunk.len(), 3);
        let mut sql = String::with_capacity(160 + vals.len() + table.len() * 3);
        sql.push_str("WITH updates(provider_id, model_id, normalized) AS (VALUES ");
        sql.push_str(&vals);
        sql.push_str(") UPDATE ");
        sql.push_str(table);
        sql.push_str(" SET model_id_normalized = updates.normalized FROM updates WHERE ");
        sql.push_str(table);
        sql.push_str(".provider_id = updates.provider_id AND ");
        sql.push_str(table);
        sql.push_str(".model_id = updates.model_id");

        let mut norm_strings = Vec::with_capacity(chunk.len());
        for (_, model_id) in chunk {
            norm_strings.push(crate::model_normalize::normalize_model_id(model_id));
        }
        let mut params: Vec<&str> = Vec::with_capacity(chunk.len() * 3);
        for ((provider_id, model_id), normalized) in chunk.iter().zip(&norm_strings) {
            params.push(provider_id.as_str());
            params.push(model_id.as_str());
            params.push(normalized.as_str());
        }
        let count = conn
            .execute(&sql, rusqlite::params_from_iter(params))
            .map_err(openproxy_db::error::map_db_error)?;
        total += count;
    }
    Ok(total)
}

fn backfill_pricing_keys(conn: &Connection) -> Result<usize> {
    let mut select = conn.prepare(
        "SELECT provider_id, model_id FROM model_capabilities_sync WHERE pricing_model_key IS NULL",
    ).map_err(openproxy_db::error::map_db_error)?;
    let rows = select
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(openproxy_db::error::map_db_error)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(openproxy_db::error::map_db_error)?;
    if rows.is_empty() {
        return Ok(0);
    }
    let tx = conn
        .unchecked_transaction()
        .map_err(openproxy_db::error::map_db_error)?;
    {
        let mut update = tx.prepare_cached(
            "UPDATE model_capabilities_sync SET pricing_model_key = ?1 WHERE provider_id = ?2 AND model_id = ?3",
        ).map_err(openproxy_db::error::map_db_error)?;
        for (provider, model) in &rows {
            update
                .execute(rusqlite::params![
                    crate::pricing::catalog_model_key(model),
                    provider,
                    model
                ])
                .map_err(openproxy_db::error::map_db_error)?;
        }
    }
    tx.commit().map_err(openproxy_db::error::map_db_error)?;
    Ok(rows.len())
}

/// Backfill capability IDs and pricing keys missing from the existing catalog.
pub fn backfill_model_id_normalized(conn: &Connection) -> Result<usize> {
    let model_rows = fetch_unnormalized_rows(conn, "models")?;
    let sync_rows = fetch_unnormalized_rows(conn, "model_capabilities_sync")?;

    let pricing_keys = backfill_pricing_keys(conn)?;
    let total = backfill_table_normalized(conn, "models", &model_rows)?
        + backfill_table_normalized(conn, "model_capabilities_sync", &sync_rows)?
        + pricing_keys;

    if total > 0 {
        tracing::info!(
            total,
            models_backfilled = model_rows.len(),
            sync_backfilled = sync_rows.len(),
            pricing_keys,
            "backfilled model_id_normalized for existing rows"
        );
    }

    Ok(total)
}

/// Recompute missing historical costs with the same cache and combo rules as recording.
pub fn recompute_costs(conn: &Connection) -> Result<usize> {
    openproxy_db::cost::backfill_usage_pricing(conn)
}
