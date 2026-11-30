use crate::error::Result;
use crate::ids::ProviderId;
use crate::models::{DiscoveredModel, UpsertResult};
use openproxy_db::models::upsert::{
    DISCOVERED_MODEL_UPSERT_SQL, prune_obsolete_models, reconnect_inserted_combo_targets,
};
use rusqlite::{Connection, params};
use std::borrow::Cow;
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

/// Read the `model_capabilities_sync` row for this provider/model pair.
///
/// Matches the enrich's own resolution order: the provider's own row first,
/// then any row sharing the normalized id. Returns `Ok(None)` when models.dev
/// has nothing to say, and degrades to `None` if the table is absent
/// (fresh databases, tests) instead of failing the whole discovery tick.
const MODELS_DEV_META_SQL: &str = "SELECT modalities_input, modalities_output, vision \
     FROM model_capabilities_sync \
     WHERE provider_id = ?1 AND model_id = ?2 \
     UNION ALL \
     SELECT modalities_input, modalities_output, vision \
     FROM model_capabilities_sync \
     WHERE model_id_normalized = ?3 AND modalities_input IS NOT NULL \
       AND NOT EXISTS (SELECT 1 FROM model_capabilities_sync x \
                        WHERE x.provider_id = ?1 AND x.model_id = ?2) \
     LIMIT 1";

fn load_models_dev_meta(
    stmt: &mut rusqlite::Statement<'_>,
    provider_id: &str,
    model_id: &str,
    normalized: &str,
) -> Option<ModelsDevMeta> {
    stmt.query_row(
        rusqlite::params![provider_id, model_id, normalized],
        map_models_dev_meta,
    )
    .ok()
}

fn map_models_dev_meta(row: &rusqlite::Row<'_>) -> rusqlite::Result<ModelsDevMeta> {
    Ok(ModelsDevMeta {
        modalities_input: row.get(0)?,
        modalities_output: row.get(1)?,
        vision: row.get::<_, Option<i64>>(2)?.map(|v| v != 0),
    })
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

            let capabilities_table_present: bool = tx
                .query_row(
                    "SELECT COUNT(*) > 0 FROM sqlite_master \
                     WHERE type = 'table' AND name = 'model_capabilities_sync'",
                    [],
                    |r| r.get::<_, i64>(0).map(|n| n != 0),
                )
                .unwrap_or(false);
            let mut dev_meta_stmt = if capabilities_table_present {
                tx.prepare(MODELS_DEV_META_SQL).ok()
            } else {
                None
            };

            let mut stmt = tx
                .prepare(DISCOVERED_MODEL_UPSERT_SQL)
                .map_err(openproxy_db::error::map_db_error)?;

            for d in discovered {
                let model_id_str = d.model_id.as_str();
                let normalized = crate::model_normalize::normalize_model_id(model_id_str);
                // models.dev is the curated authority on what a model accepts.
                // The OpenAI-compatible discovery path fabricates modalities
                // from the model name (`build_discovered_model_full`), and this
                // hourly tick runs *after* the periodic models.dev enrich, so a
                // name-based guess would otherwise overwrite the real value:
                // `step-5-preview` has no vision keyword in its name, the
                // inference answers `["text"]`, and vision is silently lost.
                // An explicit upstream declaration still wins over models.dev.
                let dev = dev_meta_stmt.as_mut().and_then(|s| {
                    load_models_dev_meta(s, provider.as_str(), model_id_str, &normalized)
                });
                let (dev_vision, dev_mod_in, dev_mod_out) = match dev {
                    Some(m) => (m.vision, m.modalities_input, m.modalities_output),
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
                        &normalized,                // 13. model_id_normalized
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
