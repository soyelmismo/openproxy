//! Key-shaping, allowlist partitioning, and tier propagation to linked API keys.

use super::{CreditTier, TierConfig, get};
use openproxy_types::ids::ApiKeyId;
use rusqlite::{Connection, OptionalExtension, params};

/// Apply a tier to a key: contract of the purchase.
///
/// - Quota caps are written verbatim (a `None` cap means no limit).
/// - Allowlists overwrite when present, `None` leaves the key untouched.
/// - An allowlist forces `only_whitelisted = 1` unless the tier says
///   otherwise, so the gate is real and not advisory.
///
/// # Errors
/// Propagates DB failures.
pub fn apply_to_key(
    conn: &Connection,
    key_id: ApiKeyId,
    config: &TierConfig,
) -> openproxy_types::Result<()> {
    let caps = crate::api_key_quotas::QuotaCaps {
        weekly_usd_cap: config.weekly_usd_cap,
        five_hour_usd_cap: config.five_hour_usd_cap,
    };
    crate::api_key_quotas::upsert(conn, key_id, &caps)?;

    // Combo entries may ride in allowed_models (merged admin selection);
    // partition before writing, and store combo ids — the shape the routing
    // gate consumes (`is_combo_allowed`).
    let (models, combos) = partition_names(
        conn,
        config.allowed_models.as_ref(),
        config.allowed_combos.as_ref(),
    )?;
    if let Some(models) = &models {
        conn.execute(
            "UPDATE api_keys SET allowed_models_json = ?1 WHERE id = ?2",
            params![serde_json::to_string(models).unwrap_or_default(), key_id.0],
        )
        .map_err(openproxy_db::error::map_db_error)?;
    }
    if let Some(providers) = &config.allowed_providers {
        conn.execute(
            "UPDATE api_keys SET allowed_providers_json = ?1 WHERE id = ?2",
            params![
                serde_json::to_string(providers).unwrap_or_default(),
                key_id.0
            ],
        )
        .map_err(openproxy_db::error::map_db_error)?;
    }
    if let Some(combos) = &combos {
        let ids = resolve_combo_ids(conn, combos)?;
        conn.execute(
            "UPDATE api_keys SET allowed_combos_json = ?1 WHERE id = ?2",
            params![ids, key_id.0],
        )
        .map_err(openproxy_db::error::map_db_error)?;
    }
    let allowlist_present = models.is_some() || combos.is_some();
    let forced_gate = config
        .only_whitelisted
        .or(if allowlist_present { Some(true) } else { None });
    if let Some(only) = forced_gate {
        conn.execute(
            "UPDATE api_keys SET only_whitelisted = ?1 WHERE id = ?2",
            params![i64::from(only), key_id.0],
        )
        .map_err(openproxy_db::error::map_db_error)?;
    }
    Ok(())
}

// ── propagation & key-shaping (moved from packages.rs: the tier domain) ──

/// Resolve combo names to the numeric combo ids the routing layer consumes
/// (`api_keys.allowed_combos_json` feeds `is_combo_allowed`). Names without a
/// live combo row are dropped: a stale entry must never lock a key out of
/// everything else.
pub(crate) fn resolve_combo_ids(
    conn: &Connection,
    names: &[String],
) -> openproxy_types::Result<String> {
    if names.is_empty() {
        return Ok("[]".into());
    }
    let mut ids: Vec<i64> = Vec::new();
    let mut stmt = conn
        .prepare("SELECT id FROM combos WHERE name = ?1 LIMIT 1")
        .map_err(openproxy_db::error::map_db_error)?;
    for name in names {
        if let Ok(id) = stmt.query_row(params![name], |r| r.get::<_, i64>(0)) {
            ids.push(id);
        }
    }
    ids.sort_unstable();
    ids.dedup();
    Ok(serde_json::to_string(&ids).unwrap_or_else(|_| "[]".into()))
}

/// Partition a tier's combined allowlist into the two wire shapes the routing
/// layer consumes: plain entries are model ids (`allowed_models_json`, what
/// `is_model_allowed` checks) and `combo:<name>` entries (or bare combo names)
/// resolve to numeric combo ids (`allowed_combos_json`, what `is_combo_allowed`
/// checks). `None` inputs yield `None` payloads (leave the column untouched).
///
/// # Errors
/// DB failures while resolving combo ids.
fn allowlist_payload(
    conn: &Connection,
    models: Option<&Vec<String>>,
    combos: Option<&Vec<String>>,
) -> openproxy_types::Result<(Option<String>, Option<String>)> {
    let mut model_ids: Vec<String> = Vec::new();
    let mut combo_names: Vec<String> = Vec::new();
    if let Some(ms) = models {
        for e in ms {
            if let Some(name) = e.strip_prefix("combo:") {
                if !name.is_empty() {
                    combo_names.push(name.to_string());
                }
            } else {
                model_ids.push(e.clone());
            }
        }
    }
    if let Some(cs) = combos {
        for e in cs {
            let name = e.strip_prefix("combo:").unwrap_or(e);
            if !name.is_empty() {
                combo_names.push(name.to_string());
            }
        }
    }
    let models_json =
        models.map(|_| serde_json::to_string(&model_ids).unwrap_or_else(|_| "[]".into()));
    let combos_json = if models.is_some() || combos.is_some() {
        Some(resolve_combo_ids(conn, &combo_names)?)
    } else {
        None
    };
    Ok((models_json, combos_json))
}

/// Split a combined allowlist into (model ids, combo names) at NAME level.
/// The admin UI sends one merged selection; entries with the `combo:` prefix
/// — and bare names matching a live combo row — are combo names, everything
/// else stays a model id. Used to store a canonical tier row: the propagation
/// layer resolves these names to numeric ids per key.
///
/// # Errors
/// Propagates DB failures.
type PartitionedNames = (Option<Vec<String>>, Option<Vec<String>>);

pub(crate) fn partition_names(
    conn: &Connection,
    models: Option<&Vec<String>>,
    combos: Option<&Vec<String>>,
) -> openproxy_types::Result<PartitionedNames> {
    if let (None, None) = (models, combos) {
        return Ok((None, None));
    }
    let mut model_ids: Vec<String> = Vec::new();
    let mut combo_names: Vec<String> = Vec::new();
    let is_combo_name = |conn: &Connection, entry: &str| -> openproxy_types::Result<bool> {
        if let Some(name) = entry.strip_prefix("combo:") {
            return Ok(!name.is_empty());
        }
        let mut stmt = conn
            .prepare("SELECT 1 FROM combos WHERE name = ?1")
            .map_err(openproxy_db::error::map_db_error)?;
        let found = stmt
            .query_row(params![entry], |_| Ok(()))
            .optional()
            .map_err(openproxy_db::error::map_db_error)?;
        Ok(found.is_some())
    };
    if let Some(ms) = models {
        for e in ms {
            if is_combo_name(conn, e)? {
                if let Some(name) = e.strip_prefix("combo:") {
                    combo_names.push(name.to_string());
                } else {
                    combo_names.push(e.clone());
                }
            } else {
                model_ids.push(e.clone());
            }
        }
    }
    if let Some(cs) = combos {
        for e in cs {
            if let Some(name) = e.strip_prefix("combo:") {
                if !name.is_empty() {
                    combo_names.push(name.to_string());
                }
            } else {
                combo_names.push(e.clone());
            }
        }
    }
    combo_names.sort();
    combo_names.dedup();
    let models_out = models.map(|_| model_ids);
    let combos_out = if models.is_some() || combos.is_some() || !combo_names.is_empty() {
        Some(combo_names)
    } else {
        None
    };
    Ok((models_out, combos_out))
}

/// Persist which tier a leveraged key inherited. This link (not the copied
/// snapshot) is what makes the tier the single source of truth: edits to the
/// tier re-shape every key pointing at it.
///
/// # Errors
/// Propagates DB failures.
pub fn set_key_tier(
    conn: &Connection,
    key_id: ApiKeyId,
    tier_id: Option<i64>,
) -> openproxy_types::Result<()> {
    conn.execute(
        "UPDATE api_keys SET tier_id = ?1 WHERE id = ?2",
        params![tier_id, key_id.0],
    )
    .map_err(openproxy_db::error::map_db_error)?;
    Ok(())
}

/// The tier's own shaping, independent of any package: caps and allowlists as
/// the tier currently defines them. This is the LIVE contract propagation
/// applies — unlike the purchase path, caps are replaced, never or-merged, so
/// removing a cap in the tier removes it from the keys.
#[must_use]
pub fn tier_own_config(tier: &CreditTier) -> TierConfig {
    let t = &tier.config;
    // Propagation always writes a definite strict-mode flag: an unrestricted
    // tier must CLEAR only_whitelisted (a stale 1 with cleared allowlists
    // denies every request).
    let gate = Some(t.only_whitelisted.unwrap_or_else(|| {
        t.allowed_models.is_some() || t.allowed_providers.is_some() || t.allowed_combos.is_some()
    }));
    TierConfig {
        weekly_usd_cap: t.weekly_usd_cap,
        five_hour_usd_cap: t.five_hour_usd_cap,
        allowed_models: t.allowed_models.clone(),
        allowed_providers: t.allowed_providers.clone(),
        allowed_combos: t.allowed_combos.clone(),
        only_whitelisted: gate,
    }
}

/// Re-shape every key linked to `tier_id` with the tier's CURRENT config.
/// Called after a tier edit: the tier is the single source of truth and the
/// keys inherit the change immediately (Miguel, 2026-11-12). Quota caps
/// are replaced, allowlists are overwritten wholesale. Returns the number of
/// keys touched.
///
/// # Errors
/// Propagates DB failures.
pub fn propagate_tier_to_keys(conn: &Connection, tier_id: i64) -> openproxy_types::Result<usize> {
    let Some(tier) = get(conn, tier_id)? else {
        return Ok(0);
    };
    let config = tier_own_config(&tier);
    let key_ids: Vec<ApiKeyId> = {
        let mut stmt = conn
            .prepare("SELECT id FROM api_keys WHERE tier_id = ?1 AND is_active = 1")
            .map_err(openproxy_db::error::map_db_error)?;
        let rows = stmt
            .query_map(params![tier_id], |row| row.get::<_, i64>(0))
            .map_err(openproxy_db::error::map_db_error)?;
        rows.collect::<Result<Vec<_>, _>>()
            .map_err(openproxy_db::error::map_db_error)?
            .into_iter()
            .map(ApiKeyId)
            .collect()
    };
    for kid in &key_ids {
        apply_to_key_forced(conn, *kid, &config)?;
    }
    Ok(key_ids.len())
}

/// Like [`apply_to_key`] but authoritative: quota caps are SET (a `None` clears
/// the previous cap) and allowlists are written even when the tier no longer
/// constrains them. Used by tier propagation, where the tier is the truth.
///
/// # Errors
/// Propagates DB failures.
pub fn apply_to_key_forced(
    conn: &Connection,
    key_id: ApiKeyId,
    config: &TierConfig,
) -> openproxy_types::Result<()> {
    let caps = crate::api_key_quotas::QuotaCaps {
        weekly_usd_cap: config.weekly_usd_cap,
        five_hour_usd_cap: config.five_hour_usd_cap,
    };
    crate::api_key_quotas::upsert(conn, key_id, &caps)?;
    let (models_json, combos_json) = allowlist_payload(
        conn,
        config.allowed_models.as_ref(),
        config.allowed_combos.as_ref(),
    )?;
    if let Some(payload) = models_json {
        conn.execute(
            "UPDATE api_keys SET allowed_models_json = ?1 WHERE id = ?2",
            params![payload, key_id.0],
        )
        .map_err(openproxy_db::error::map_db_error)?;
    } else {
        // Unrestricted tier: the tier owns the truth, so the inherited
        // allowlist is cleared, not preserved (a stale list + strict mode
        // would lock the key out of everything).
        conn.execute(
            "UPDATE api_keys SET allowed_models_json = NULL WHERE id = ?1",
            params![key_id.0],
        )
        .map_err(openproxy_db::error::map_db_error)?;
    }
    conn.execute(
        "UPDATE api_keys SET allowed_providers_json = ?1 WHERE id = ?2",
        params![
            config
                .allowed_providers
                .as_ref()
                .map(serde_json::to_string)
                .transpose()
                .map_err(|e| openproxy_types::CoreError::Internal(e.to_string()))?,
            key_id.0
        ],
    )
    .map_err(openproxy_db::error::map_db_error)?;
    if let Some(payload) = combos_json {
        conn.execute(
            "UPDATE api_keys SET allowed_combos_json = ?1 WHERE id = ?2",
            params![payload, key_id.0],
        )
        .map_err(openproxy_db::error::map_db_error)?;
    } else {
        conn.execute(
            "UPDATE api_keys SET allowed_combos_json = NULL WHERE id = ?1",
            params![key_id.0],
        )
        .map_err(openproxy_db::error::map_db_error)?;
    }
    if let Some(only) = config.only_whitelisted {
        conn.execute(
            "UPDATE api_keys SET only_whitelisted = ?1 WHERE id = ?2",
            params![i64::from(only), key_id.0],
        )
        .map_err(openproxy_db::error::map_db_error)?;
    }
    Ok(())
}
