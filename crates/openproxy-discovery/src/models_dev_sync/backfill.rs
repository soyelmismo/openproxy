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

const PRICING_KEY_BATCH_SIZE: usize = 1000;

fn backfill_pricing_keys(conn: &Connection) -> Result<usize> {
    let mut total = 0usize;
    let mut batch: Vec<(String, String)> = Vec::with_capacity(PRICING_KEY_BATCH_SIZE);

    loop {
        batch.clear();
        {
            let mut select = conn
                .prepare_cached(
                    "SELECT provider_id, model_id FROM model_capabilities_sync \
                     WHERE pricing_model_key IS NULL LIMIT 1000",
                )
                .map_err(openproxy_db::error::map_db_error)?;
            let rows = select
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .map_err(openproxy_db::error::map_db_error)?;
            for row in rows {
                batch.push(row.map_err(openproxy_db::error::map_db_error)?);
            }
        }
        if batch.is_empty() {
            break;
        }
        let tx = conn
            .unchecked_transaction()
            .map_err(openproxy_db::error::map_db_error)?;
        {
            let mut update = tx
                .prepare_cached(
                    "UPDATE model_capabilities_sync SET pricing_model_key = ?1 \
                     WHERE provider_id = ?2 AND model_id = ?3",
                )
                .map_err(openproxy_db::error::map_db_error)?;
            for (provider, model) in &batch {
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
        total += batch.len();
        if batch.len() < PRICING_KEY_BATCH_SIZE {
            break;
        }
    }
    Ok(total)
}

/// Backfill capability IDs and pricing keys missing from the existing catalog.
pub fn backfill_model_id_normalized(conn: &Connection) -> Result<usize> {
    let (models_backfilled, models_updated) = {
        let model_rows = fetch_unnormalized_rows(conn, "models")?;
        let count = model_rows.len();
        let updated = backfill_table_normalized(conn, "models", &model_rows)?;
        drop(model_rows);
        (count, updated)
    };
    let (sync_backfilled, sync_updated) = {
        let sync_rows = fetch_unnormalized_rows(conn, "model_capabilities_sync")?;
        let count = sync_rows.len();
        let updated = backfill_table_normalized(conn, "model_capabilities_sync", &sync_rows)?;
        drop(sync_rows);
        (count, updated)
    };
    let pricing_keys = backfill_pricing_keys(conn)?;
    let total = models_updated + sync_updated + pricing_keys;

    if total > 0 {
        tracing::info!(
            total,
            models_backfilled,
            sync_backfilled,
            pricing_keys,
            "backfilled model_id_normalized for existing rows"
        );
    }

    Ok(total)
}
