use crate::error::Result;
use crate::ids::ProviderId;
use crate::models::{DiscoveredModel, UpsertResult};
use openproxy_db::models::upsert::{prune_obsolete_models, reconnect_inserted_combo_targets};
use rusqlite::{Connection, params};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::time::Duration;

pub struct SyncDiff<'a> {
    pub discovered_set: std::collections::HashSet<&'a str>,
    pub new_models: Vec<&'a DiscoveredModel>,
    // owned here so `deleted_models` needs no clone
    pub existing_rows: Vec<(String, i64, Option<String>)>,
}

impl SyncDiff<'_> {
    pub fn deleted_models(&self) -> impl Iterator<Item = (&str, Option<&str>)> {
        self.existing_rows
            .iter()
            .filter(|(m, _, _)| !self.discovered_set.contains(m.as_str()))
            .map(|(m, _, dn)| (m.as_str(), dn.as_deref()))
    }
}

pub fn compute_diff<'a>(
    conn: &Connection,
    provider: &ProviderId,
    discovered: &'a [DiscoveredModel],
) -> Result<SyncDiff<'a>> {
    let existing_rows: Vec<(String, i64, Option<String>)> = {
        let mut stmt = conn
            .prepare("SELECT model_id, id, display_name FROM models WHERE provider_id = ?")
            .map_err(openproxy_db::error::map_db_error)?;
        let rows = stmt
            .query_map([provider.as_str()], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            })
            .map_err(openproxy_db::error::map_db_error)?;
        rows.map(|r| r.map_err(openproxy_db::error::map_db_error))
            .collect::<Result<Vec<_>>>()?
    };

    let existing: std::collections::HashSet<&str> =
        existing_rows.iter().map(|(m, _, _)| m.as_str()).collect();

    let discovered_set: std::collections::HashSet<&str> =
        discovered.iter().map(|d| d.model_id.as_str()).collect();

    let mut new_models = Vec::new();
    for d in discovered {
        if !existing.contains(d.model_id.as_str()) {
            new_models.push(d);
        }
    }

    Ok(SyncDiff {
        discovered_set,
        new_models,
        existing_rows,
    })
}

pub type SyncNotificationItem = (i64, &'static str, serde_json::Value);
pub type SyncTransactionResult = (UpsertResult, Vec<SyncNotificationItem>);

/// Curated metadata for one model, as models.dev knows it.
///
/// Every field is optional: a provider models.dev does not cover simply has no
/// row, and then discovery falls back to what the upstream declared and finally
/// to the name-based inference, exactly as before.
struct ModelsDevMeta {
    modalities_input: Option<String>,
    modalities_output: Option<String>,
    /// `Some(true)` / `Some(false)` when models.dev states a verdict; `None`
    /// when it does not cover the model.
    vision: Option<bool>,
}

/// Diff-aware discovered-model upsert: identical to `DISCOVERED_MODEL_UPSERT_SQL`
/// except `ON CONFLICT DO UPDATE` skips rewriting unchanged rows.
const DIFF_AWARE_DISCOVERED_MODEL_UPSERT_SQL: &str = "\
    INSERT INTO models (\
        provider_id, model_id, display_name, target_format, \
        discovered_at, expires_at, \
        context_length, max_output_tokens, \
        input_modalities_json, output_modalities_json, \
        model_type, family, capabilities_json, model_id_normalized\
     ) VALUES (\
        ?, ?, ?, ?, datetime('now'), datetime('now', '+' || ? || ' seconds'), \
        ?, ?, ?, ?, COALESCE(?, 'chat'), ?, ?, ?\
     ) ON CONFLICT(provider_id, model_id) DO UPDATE SET \
        display_name = excluded.display_name, \
        target_format = excluded.target_format, \
        context_length = COALESCE(excluded.context_length, context_length), \
        max_output_tokens = COALESCE(excluded.max_output_tokens, max_output_tokens), \
        input_modalities_json = COALESCE(excluded.input_modalities_json, input_modalities_json), \
        output_modalities_json = COALESCE(excluded.output_modalities_json, output_modalities_json), \
        model_type = CASE \
            WHEN models.custom = 1 THEN COALESCE(models.model_type, excluded.model_type) \
            WHEN models.model_type = 'audio' AND excluded.model_type = 'chat' THEN excluded.model_type \
            WHEN models.model_type = 'chat' AND excluded.model_type != 'chat' THEN excluded.model_type \
            WHEN models.model_type = 'embedding' AND excluded.model_type = 'rerank' THEN excluded.model_type \
            ELSE COALESCE(models.model_type, excluded.model_type) \
        END, \
        family = COALESCE(excluded.family, family), \
        capabilities_json = COALESCE(excluded.capabilities_json, capabilities_json), \
        model_id_normalized = COALESCE(excluded.model_id_normalized, model_id_normalized) \
     WHERE models.display_name IS NOT excluded.display_name \
        OR models.target_format IS NOT excluded.target_format \
        OR COALESCE(excluded.context_length, models.context_length) IS NOT models.context_length \
        OR COALESCE(excluded.max_output_tokens, models.max_output_tokens) IS NOT models.max_output_tokens \
        OR COALESCE(excluded.input_modalities_json, models.input_modalities_json) IS NOT models.input_modalities_json \
        OR COALESCE(excluded.output_modalities_json, models.output_modalities_json) IS NOT models.output_modalities_json \
        OR (CASE \
                WHEN models.custom = 1 THEN COALESCE(models.model_type, excluded.model_type) \
                WHEN models.model_type = 'audio' AND excluded.model_type = 'chat' THEN excluded.model_type \
                WHEN models.model_type = 'chat' AND excluded.model_type != 'chat' THEN excluded.model_type \
                WHEN models.model_type = 'embedding' AND excluded.model_type = 'rerank' THEN excluded.model_type \
                ELSE COALESCE(models.model_type, excluded.model_type) \
            END) IS NOT models.model_type \
        OR COALESCE(excluded.family, models.family) IS NOT models.family \
        OR COALESCE(excluded.capabilities_json, models.capabilities_json) IS NOT models.capabilities_json \
        OR COALESCE(excluded.model_id_normalized, models.model_id_normalized) IS NOT models.model_id_normalized";

const NORM_LOOKUP_BATCH_SIZE: usize = 500;

struct ModelsDevMetaCache {
    by_exact: HashMap<String, ModelsDevMeta>,
    by_norm: HashMap<String, ModelsDevMeta>,
}

impl ModelsDevMetaCache {
    fn load(
        conn: &Connection,
        provider_id: &str,
        discovered: &[DiscoveredModel],
        normalized_ids: &[String],
    ) -> Self {
        let mut by_exact: HashMap<String, ModelsDevMeta> = HashMap::new();
        let mut by_norm: HashMap<String, ModelsDevMeta> = HashMap::new();

        let table_present = conn
            .query_row(
                "SELECT COUNT(*) > 0 FROM sqlite_master \
                 WHERE type = 'table' AND name = 'model_capabilities_sync'",
                [],
                |r| r.get::<_, i64>(0).map(|n| n != 0),
            )
            .unwrap_or(false);
        if !table_present {
            return Self { by_exact, by_norm };
        }

        if let Ok(mut stmt) = conn.prepare_cached(
            "SELECT model_id, modalities_input, modalities_output, vision \
             FROM model_capabilities_sync WHERE provider_id = ?1",
        ) && let Ok(mut rows) = stmt.query([provider_id])
        {
            while let Ok(Some(row)) = rows.next() {
                if let Ok(model_id) = row.get::<_, String>(0) {
                    by_exact.insert(
                        model_id,
                        ModelsDevMeta {
                            modalities_input: row.get(1).ok().flatten(),
                            modalities_output: row.get(2).ok().flatten(),
                            vision: row.get::<_, Option<i64>>(3).ok().flatten().map(|v| v != 0),
                        },
                    );
                }
            }
        }

        let mut seen_pending: HashSet<&str> = HashSet::new();
        let pending_norms: Vec<&str> = discovered
            .iter()
            .zip(normalized_ids.iter())
            .filter(|(d, _)| !by_exact.contains_key(d.model_id.as_str()))
            .filter_map(|(_, norm)| {
                let s = norm.as_str();
                seen_pending.insert(s).then_some(s)
            })
            .collect();

        for chunk in pending_norms.chunks(NORM_LOOKUP_BATCH_SIZE) {
            let mut sql = String::with_capacity(140 + chunk.len() * 2);
            sql.push_str(
                "SELECT model_id_normalized, modalities_input, modalities_output, vision                  FROM model_capabilities_sync                  WHERE modalities_input IS NOT NULL AND model_id_normalized IN (",
            );
            for idx in 0..chunk.len() {
                if idx > 0 {
                    sql.push(',');
                }
                sql.push('?');
            }
            sql.push(')');

            if let Ok(mut stmt) = conn.prepare(&sql)
                && let Ok(mut rows) = stmt.query(rusqlite::params_from_iter(chunk.iter().copied()))
            {
                while let Ok(Some(row)) = rows.next() {
                    if let Ok(norm) = row.get::<_, String>(0)
                        && !by_norm.contains_key(&norm)
                    {
                        by_norm.insert(
                            norm,
                            ModelsDevMeta {
                                modalities_input: row.get(1).ok().flatten(),
                                modalities_output: row.get(2).ok().flatten(),
                                vision: row.get::<_, Option<i64>>(3).ok().flatten().map(|v| v != 0),
                            },
                        );
                    }
                }
            }
        }

        Self { by_exact, by_norm }
    }

    fn get(&self, model_id: &str, normalized: &str) -> Option<&ModelsDevMeta> {
        self.by_exact
            .get(model_id)
            .or_else(|| self.by_norm.get(normalized))
    }
}

/// Apply models.dev's vision verdict on top of the capabilities discovery
/// derived, without inventing the other flags.
///
/// A `None` verdict leaves the discovered value untouched — that is the
/// pre-patch behaviour, and the safe one: only a model models.dev actually
/// covers gets corrected.
fn merge_capabilities(
    mut caps: openproxy_types::ModelCapabilities,
    vision: Option<bool>,
) -> openproxy_types::ModelCapabilities {
    if let Some(v) = vision {
        caps.vision = Some(v);
    }
    caps
}

pub fn execute_sync_transaction(
    conn: &Connection,
    provider: &ProviderId,
    discovered: &[DiscoveredModel],
    diff: &SyncDiff,
    ttl: Duration,
) -> Result<SyncTransactionResult> {
    let normalized_ids: Vec<String> = discovered
        .iter()
        .map(|d| crate::model_normalize::normalize_model_id(d.model_id.as_str()))
        .collect();
    let dev_meta_cache =
        ModelsDevMetaCache::load(conn, provider.as_str(), discovered, &normalized_ids);

    openproxy_db::error::with_busy_retry("execute_sync_transaction", || {
        let mut total = 0usize;
        let mut new_model_ids: Vec<crate::ids::ModelId> = Vec::new();
        let ttl_secs = ttl.as_secs() as i64;
        let mut inserted_model_ids: Vec<&str> = Vec::new();

        let tx = conn
            .unchecked_transaction()
            .map_err(openproxy_db::error::map_db_error)?;

        {
            let new_models_set: std::collections::HashSet<&str> = diff
                .new_models
                .iter()
                .map(|n| n.model_id.as_str())
                .collect();

            let mut stmt = tx
                .prepare(DIFF_AWARE_DISCOVERED_MODEL_UPSERT_SQL)
                .map_err(openproxy_db::error::map_db_error)?;

            for (d, normalized) in discovered.iter().zip(normalized_ids.iter()) {
                let model_id_str = d.model_id.as_str();
                // models.dev is the curated authority on what a model accepts.
                // The OpenAI-compatible discovery path fabricates modalities
                // from the model name (`build_discovered_model_full`), and this
                // hourly tick runs *after* the periodic models.dev enrich, so a
                // name-based guess would otherwise overwrite the real value:
                // `step-5-preview` has no vision keyword in its name, the
                // inference answers `["text"]`, and vision is silently lost.
                // An explicit upstream declaration still wins over models.dev.
                let (dev_vision, dev_mod_in, dev_mod_out) =
                    match dev_meta_cache.get(model_id_str, normalized) {
                        Some(m) => (
                            m.vision,
                            m.modalities_input.clone(),
                            m.modalities_output.clone(),
                        ),
                        None => (None, None, None),
                    };
                let caps = merge_capabilities(
                    d.capabilities.clone().unwrap_or_else(|| {
                        openproxy_types::capabilities::infer_capabilities(model_id_str)
                    }),
                    dev_vision,
                );
                let caps_json = caps.to_json();
                let input_mods_json = dev_mod_in
                    .or_else(|| {
                        d.input_modalities
                            .as_ref()
                            .and_then(|v| serde_json::to_string(v).ok())
                    })
                    .or_else(|| {
                        Some(openproxy_types::capabilities::infer_input_modalities_json(
                            model_id_str,
                        ))
                    });
                let output_mods_json = dev_mod_out
                    .or_else(|| {
                        d.output_modalities
                            .as_ref()
                            .and_then(|v| serde_json::to_string(v).ok())
                    })
                    .or_else(|| {
                        Some(openproxy_types::capabilities::infer_output_modalities_json(
                            model_id_str,
                        ))
                    });
                let inferred_type: &str = d.model_type.as_deref().unwrap_or_else(|| {
                    openproxy_types::capabilities::infer_model_type(model_id_str)
                });
                let inferred_family: Option<Cow<'_, str>> = match d.family.as_deref() {
                    Some(f) => Some(Cow::Borrowed(f)),
                    None => {
                        openproxy_types::capabilities::infer_family(model_id_str).map(Cow::Owned)
                    }
                };

                let is_new = new_models_set.contains(model_id_str);
                if is_new {
                    new_model_ids.push(d.model_id.clone());
                    inserted_model_ids.push(model_id_str);
                }

                let changed = stmt
                    .execute(params![
                        provider.as_str(),          // 1. provider_id
                        model_id_str,               // 2. model_id
                        d.display_name,             // 3. display_name
                        d.target_format.as_str(),   // 4. target_format
                        ttl_secs,                   // 5. (used in the datetime '+? seconds' expr)
                        d.context_length,           // 6. context_length
                        d.max_output_tokens,        // 7. max_output_tokens
                        input_mods_json,            // 8. input_modalities_json
                        output_mods_json,           // 9. output_modalities_json
                        inferred_type,              // 10. model_type
                        inferred_family.as_deref(), // 11. family
                        caps_json,                  // 12. capabilities_json
                        normalized.as_str(),        // 13. model_id_normalized
                    ])
                    .map_err(openproxy_db::error::map_db_error)?;
                total += changed;
            }
        }

        prune_obsolete_models(&tx, provider, discovered)?;

        let events = generate_events(&tx, provider, diff)?;

        let updated = reconnect_inserted_combo_targets(
            &tx,
            provider,
            &inserted_model_ids,
            openproxy_db::error::map_db_error,
        )?;
        if updated > 0 {
            tracing::info!(
                target: "openproxy.core.models",
                provider = %provider,
                reconnected_targets = updated,
                "gate F1: reconnected orphan combo_targets to re-inserted model",
            );
        }

        tx.commit().map_err(openproxy_db::error::map_db_error)?;

        Ok((
            UpsertResult {
                touched: total,
                new_model_ids: new_model_ids.into(),
            },
            events,
        ))
    })
}

pub fn generate_events(
    tx: &rusqlite::Transaction,
    provider: &ProviderId,
    diff: &SyncDiff,
) -> Result<Vec<(i64, &'static str, serde_json::Value)>> {
    let mut events = Vec::new();

    let notifications_present: bool = tx
        .query_row(
            "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type = 'table' AND name = 'notifications'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .is_ok_and(|n| n != 0);

    if !notifications_present {
        return Ok(events);
    }

    // gate off: write no notification rows inside this transaction and return no
    // events, so the caller broadcasts nothing
    if !crate::notifications::is_enabled() {
        return Ok(events);
    }

    let (prune_models, notif_keyword_only, auto_activate_keyword) = tx
        .query_row(
            "SELECT prune_models, notif_keyword_only, auto_activate_keyword FROM providers WHERE id = ?1",
            rusqlite::params![provider.as_str()],
            |r| {
                Ok((
                    r.get::<_, i64>(0).unwrap_or(1) != 0,
                    r.get::<_, i64>(1).unwrap_or(0) != 0,
                    r.get::<_, Option<String>>(2).unwrap_or_default(),
                ))
            },
        )
        .unwrap_or((true, false, None));

    let kw_lower = auto_activate_keyword
        .as_deref()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let matches_keyword = |id: &str, name: Option<&str>| -> bool {
        if kw_lower.is_empty() {
            return true;
        }
        contains_ascii_case_insensitive(id, &kw_lower)
            || name.is_some_and(|n| contains_ascii_case_insensitive(n, &kw_lower))
    };

    let already_notified: std::collections::HashSet<String> = {
        let mut stmt = tx
            .prepare(
                "SELECT dedup_key FROM notifications \
                 WHERE kind = ?1 AND provider_id = ?2 AND dedup_key IS NOT NULL",
            )
            .map_err(openproxy_db::error::map_db_error)?;
        let rows = stmt
            .query_map(
                rusqlite::params![crate::notifications::KIND_MODEL_NEW, provider.as_str()],
                |r| r.get::<_, String>(0),
            )
            .map_err(openproxy_db::error::map_db_error)?;
        rows.filter_map(std::result::Result::ok).collect()
    };

    let new_models_rows: Vec<_> = diff
        .new_models
        .iter()
        .filter(|d| {
            !notif_keyword_only || matches_keyword(d.model_id.as_str(), d.display_name.as_deref())
        })
        .filter_map(|d| {
            let dedup = format!("{}:{}", provider.as_str(), d.model_id.as_str());
            if already_notified.contains(&dedup) {
                return None;
            }
            let payload = serde_json::json!({
                "provider_id": provider.as_str(),
                "model_id": d.model_id.as_str(),
                "display_name": d.display_name,
                "target_format": d.target_format.as_str(),
                "context_length": d.context_length,
            });
            Some((payload, Some(dedup), Some(provider.as_str().to_string())))
        })
        .collect();

    if !new_models_rows.is_empty()
        && let Ok(results) = crate::notifications::insert_many_gated(
            tx,
            crate::notifications::KIND_MODEL_NEW,
            &new_models_rows,
        )
    {
        for (id, payload) in results {
            events.push((id, crate::notifications::KIND_MODEL_NEW, payload));
        }
    }

    let deleted_models_rows: Vec<_> = if prune_models {
        let still_existing: std::collections::HashSet<String> = {
            let mut stmt = tx
                .prepare("SELECT model_id FROM models WHERE provider_id = ?1")
                .map_err(openproxy_db::error::map_db_error)?;
            let rows = stmt
                .query_map(rusqlite::params![provider.as_str()], |r| {
                    r.get::<_, String>(0)
                })
                .map_err(openproxy_db::error::map_db_error)?;
            rows.filter_map(std::result::Result::ok).collect()
        };

        diff.deleted_models()
            .filter(|(model_id, display_name)| {
                if still_existing.contains(*model_id) {
                    return false;
                }
                if notif_keyword_only && !matches_keyword(model_id, *display_name) {
                    return false;
                }
                true
            })
            .map(|(model_id, display_name)| {
                let payload = serde_json::json!({
                    "provider_id": provider.as_str(),
                    "model_id": model_id,
                    "display_name": display_name,
                });
                let dedup = format!("{}:{}", provider.as_str(), model_id);
                (payload, Some(dedup), Some(provider.as_str().to_string()))
            })
            .collect()
    } else {
        Vec::new()
    };

    if let Ok(results) = crate::notifications::insert_many_gated(
        tx,
        crate::notifications::KIND_MODEL_GONE,
        &deleted_models_rows,
    ) {
        for (id, payload) in results {
            events.push((id, crate::notifications::KIND_MODEL_GONE, payload));
        }
    }

    Ok(events)
}

fn contains_ascii_case_insensitive(haystack: &str, needle_lower: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle_lower.as_bytes();
    if n.is_empty() {
        return true;
    }
    if n.len() > h.len() {
        return false;
    }
    h.windows(n.len()).any(|w| {
        w.iter()
            .zip(n)
            .all(|(&hb, &nb)| hb.to_ascii_lowercase() == nb)
    })
}

pub fn broadcast_notifications(
    conn: &Connection,
    events: &[(i64, &'static str, serde_json::Value)],
) {
    for (id, kind, payload) in events {
        let _ = crate::notifications::broadcast_one(conn, *id, kind, payload);
    }
}
