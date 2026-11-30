//! Auto-seed built-in providers on first run.
//!
//! The list corresponds 1:1 to the adapters in
//! [`openproxy_adapters::adapters::builtin_adapters`], so a fresh install shows them
//! in the dashboard and accepts them by id in API calls without hand-creation.
//!
//! Idempotent: each insert is skipped when the row exists, so the function is
//! safe on every startup and only ever adds rows.

use crate::capabilities;
use crate::error::Result;
use crate::ids::ProviderId;
use crate::providers::{self, AuthType, ProviderFormat};
use rusqlite::{Connection, params};

pub use openproxy_adapters::adapters::{builtin_provider_ids, is_builtin_provider as is_builtin};
/// Id of the synthetic "combo" provider row, the placeholder `provider_id` on
/// sub-combo targets. `active = 1` and `format = 'openai'` let sub-combo rows pass
/// the `combo_targets` join on `p.active = 1`, and no adapter is registered
/// against it: routing flattens the sub-combo's children into the parent instead.
pub use openproxy_types::providers::VIRTUAL_COMBO_PROVIDER_ID;

/// Insert any missing built-in providers, returning how many rows were created.
/// `AppState::new` calls this right after the migrations run.
///
/// A [`CoreError::Validation`] here means one of the seeded enum literals is
/// invalid, which is a programmer error; a [`CoreError::Database`] is a real I/O
/// failure the caller should surface.
fn serialize_extra_headers(headers: &[(String, String)]) -> Option<String> {
    if headers.is_empty() {
        return None;
    }
    let map: std::collections::HashMap<&str, &str> = headers
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    serde_json::to_string(&map).ok()
}

fn seed_single_adapter(
    conn: &Connection,
    adapter: &openproxy_adapters::adapters::ProviderAdapterEnum,
) -> Result<bool> {
    let conf = adapter.config();
    if let Some(existing) = providers::get(conn, &conf.id)? {
        let auth = conf.auth_type;
        if existing.auth_type != auth {
            conn.execute(
                "UPDATE providers SET auth_type = ?1 WHERE id = ?2",
                rusqlite::params![auth.as_str(), conf.id.as_str()],
            )
            .map_err(openproxy_db::error::map_db_error_ctx(
                "update builtin auth_type",
            ))?;
        }
        if conf.id.as_str() == "minimax" && existing.base_url.contains("api.minimax.io") {
            conn.execute(
                "UPDATE providers SET base_url = ?1 WHERE id = ?2",
                rusqlite::params![conf.base_url.as_str(), conf.id.as_str()],
            )
            .map_err(openproxy_db::error::map_db_error_ctx(
                "update builtin base_url",
            ))?;
        }
        if conf.id.as_str() == "codebuddy" && existing.base_url.contains("codebuddy.") {
            conn.execute(
                "UPDATE providers SET base_url = ?1 WHERE id = ?2",
                rusqlite::params![conf.base_url.as_str(), conf.id.as_str()],
            )
            .map_err(openproxy_db::error::map_db_error_ctx(
                "update builtin base_url",
            ))?;
        }
        if conf.id.as_str() == "eac" && existing.base_url.contains("dtyg123") {
            conn.execute(
                "UPDATE providers SET base_url = ?1 WHERE id = ?2",
                rusqlite::params![conf.base_url.as_str(), conf.id.as_str()],
            )
            .map_err(openproxy_db::error::map_db_error_ctx(
                "update builtin base_url",
            ))?;
        }
        return Ok(false);
    }

    let auth = conf.auth_type;
    let fmt = conf.format;
    let extra_headers = serialize_extra_headers(&conf.extra_headers);
    let rate_limit_scope = providers::RateLimitScope::parse(&conf.rate_limit_scope)
        .unwrap_or(providers::RateLimitScope::Account);

    providers::create(
        conn,
        providers::NewProvider {
            id: &conf.id,
            name: &conf.name,
            base_url: &conf.base_url,
            auth_type: auth,
            format: fmt,
            extra_headers_json: extra_headers.as_deref(),
            auto_activate_keyword: None,
            rate_limit_scope,
        },
    )?;
    Ok(true)
}

/// Seed the built-in providers (OpenAI, Anthropic, Gemini, Groq, OpenRouter, etc.).
pub fn seed_builtin_providers(conn: &Connection) -> Result<usize> {
    let mut seeded = 0;
    for adapter in openproxy_adapters::adapters::builtin_adapters() {
        if seed_single_adapter(conn, &adapter)? {
            seeded += 1;
        }
    }
    // CodeBuddy provider points at the international edition (workbuddy.ai).
    // Older rows stored either the retired codebuddy.ai host (now sinkholed in
    // public DNS) or the codebuddy.cn regional host.
    let _ = conn.execute(
        "UPDATE providers SET base_url = 'https://www.workbuddy.ai/v2' \
         WHERE id = 'codebuddy' \
           AND base_url LIKE '%codebuddy.%'",
        [],
    );
    // Legacy CodeBuddy accounts stored a 1-year token expiry, which suppressed
    // proactive refresh past Keycloak's 24h idle timeout.
    let _ = conn.execute(
        "UPDATE accounts SET expires_at = datetime('now') \
         WHERE provider_id = 'codebuddy' \
           AND (expires_at IS NULL OR expires_at > datetime('now', '+86400 seconds'))",
        [],
    );
    Ok(seeded)
}

/// Insert the virtual "combo" provider row. Separate from [`seed_builtin_providers`]
/// because admin deletion protection does not cover it: no adapter is registered
/// against it, and the row exists only to satisfy the `combo_targets.provider_id`
/// NOT-NULL + FK constraint and the `list_targets` `p.active = 1` join filter.
///
/// Returns `true` when a row was inserted.
pub fn seed_virtual_combo_provider(conn: &Connection) -> Result<bool> {
    let id_typed = ProviderId::new(VIRTUAL_COMBO_PROVIDER_ID);
    if providers::get(conn, &id_typed)?.is_some() {
        return Ok(false);
    }
    providers::create(
        conn,
        providers::NewProvider {
            id: &id_typed,
            name: "Virtual provider for sub-combo targets",
            base_url: "https://invalid.local/combo",
            auth_type: AuthType::Bearer,
            format: ProviderFormat::Openai,
            extra_headers_json: None,
            auto_activate_keyword: None,
            rate_limit_scope: providers::RateLimitScope::Account,
        },
    )?;
    Ok(true)
}

fn needs_model_type_fix(current_type: &str, inferred_type: &str) -> bool {
    current_type.is_empty()
        || (current_type == "chat" && inferred_type != "chat")
        || (current_type == "audio" && inferred_type == "chat")
        || (current_type == "embedding" && inferred_type == "rerank")
}

/// Whether a row's stored modalities are narrower than what inference now says.
///
/// Rows populated by an older inference pass keep their original value because
/// the update uses `COALESCE`, so a model that gained a modality upstream stays
/// text-only forever. This detects that case.
///
/// The check is deliberately one-directional: it fires only when inference
/// covers everything stored and adds more. A stored value that names a modality
/// inference does not is a choice, not staleness, and must survive untouched.
/// Custom rows never reach here, they return early above.
fn modalities_are_stale(stored: Option<&str>, inferred: &str) -> bool {
    let Some(stored) = stored else {
        return false;
    };
    if stored.trim() == inferred {
        return false;
    }
    let Ok(stored_list) = serde_json::from_str::<Vec<String>>(stored) else {
        return false;
    };
    let Ok(inferred_list) = serde_json::from_str::<Vec<String>>(inferred) else {
        return false;
    };
    let covers_everything_stored = stored_list
        .iter()
        .all(|modality| inferred_list.contains(modality));
    let adds_something_new = inferred_list
        .iter()
        .any(|modality| !stored_list.contains(modality));
    covers_everything_stored && adds_something_new
}

struct BackfillModelRow {
    row_id: i64,
    model_id: String,
    context_length: Option<i64>,
    capabilities_json: Option<String>,
    model_type: String,
    input_modalities_json: Option<String>,
}

const BACKFILL_UPDATE_COALESCE_SQL: &str = "UPDATE models SET \
    context_length         = COALESCE(?1, context_length), \
    max_output_tokens      = COALESCE(?2, max_output_tokens), \
    capabilities_json      = COALESCE(?3, capabilities_json), \
    model_type             = ?4, \
    input_modalities_json  = COALESCE(?5, input_modalities_json), \
    output_modalities_json = ?6, \
    family                 = COALESCE(?7, family) \
 WHERE id = ?8";

const BACKFILL_UPDATE_OVERWRITE_SQL: &str = "UPDATE models SET \
    context_length         = COALESCE(?1, context_length), \
    max_output_tokens      = COALESCE(?2, max_output_tokens), \
    capabilities_json      = COALESCE(?3, capabilities_json), \
    model_type             = ?4, \
    input_modalities_json  = ?5, \
    output_modalities_json = ?6, \
    family                 = COALESCE(?7, family) \
 WHERE id = ?8";

fn update_single_model_metadata(conn: &Connection, m: &BackfillModelRow) -> Result<usize> {
    let model_id = m.model_id.as_str();
    let inferred_model_type = capabilities::infer_model_type(model_id);
    let model_type_needs_fix = needs_model_type_fix(&m.model_type, inferred_model_type);
    let input_mods = capabilities::infer_input_modalities_json(model_id);
    let modalities_stale = modalities_are_stale(m.input_modalities_json.as_deref(), &input_mods);

    if m.context_length.is_some()
        && m.capabilities_json.is_some()
        && !model_type_needs_fix
        && !modalities_stale
    {
        return Ok(0);
    }

    let context_length = capabilities::infer_context_length(model_id);
    let max_output_tokens = capabilities::infer_max_output_tokens(model_id);
    let caps = capabilities::infer_capabilities(model_id);
    let caps_json = caps.to_json();
    let output_mods = capabilities::infer_output_modalities_json(model_id);

    let model_type = if model_type_needs_fix {
        inferred_model_type
    } else {
        m.model_type.as_str()
    };
    let family = capabilities::infer_family(model_id);

    // A stale row must be overwritten, not preserved by COALESCE.
    let sql = if modalities_stale {
        BACKFILL_UPDATE_OVERWRITE_SQL
    } else {
        BACKFILL_UPDATE_COALESCE_SQL
    };

    let mut stmt = conn
        .prepare_cached(sql)
        .map_err(|e| crate::error::CoreError::Database {
            message: format!("backfill_model_metadata for {model_id}: {e}"),
            source: Some(std::sync::Arc::new(e)),
        })?;
    stmt.execute(params![
        context_length,
        max_output_tokens,
        caps_json,
        model_type,
        input_mods,
        output_mods,
        family,
        m.row_id,
    ])
    .map_err(|e| crate::error::CoreError::Database {
        message: format!("backfill_model_metadata for {model_id}: {e}"),
        source: Some(std::sync::Arc::new(e)),
    })
}

/// Backfill model-metadata columns for rows inserted before migration 000014.
pub fn backfill_model_metadata(conn: &Connection) -> Result<u64> {
    let rows: Vec<BackfillModelRow> = {
        let mut stmt = conn
            .prepare(
                "SELECT id, model_id, context_length, capabilities_json, model_type, input_modalities_json \
                 FROM models WHERE custom = 0",
            )
            .map_err(openproxy_db::error::map_db_error)?;
        let mapped = stmt
            .query_map([], |r| {
                Ok(BackfillModelRow {
                    row_id: r.get(0)?,
                    model_id: r.get(1)?,
                    context_length: r.get(2)?,
                    capabilities_json: r.get(3)?,
                    model_type: r.get(4)?,
                    input_modalities_json: r.get(5)?,
                })
            })
            .map_err(openproxy_db::error::map_db_error)?;
        mapped
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(openproxy_db::error::map_db_error)?
    };

    let mut updated = 0u64;
    for m in &rows {
        updated += update_single_model_metadata(conn, m)? as u64;
    }

    Ok(updated)
}

#[cfg(test)]
#[path = "../tests/unit/seed.rs"]
mod tests;
