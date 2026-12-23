//! Capability and metadata enrichment from the `model_capabilities_sync` table.

use super::backfill::backfill_model_id_normalized;
use crate::error::Result;
use openproxy_adapters::adapters::opencode_common::{
    is_opencode_muse_ember, is_opencode_subq_savant,
};
use rusqlite::{Connection, params};
use std::collections::HashMap;

struct SyncCapRow {
    provider_id: String,
    context_length: Option<i64>,
    max_output_tokens: Option<i64>,
    vision: Option<i64>,
    tool_call: Option<i64>,
    reasoning: Option<i64>,
    structured_output: Option<i64>,
    modalities_input: Option<String>,
    modalities_output: Option<String>,
    family: Option<String>,
}

struct ModelRow {
    provider_id: String,
    model_id: String,
    custom: i64,
    model_id_normalized: Option<String>,
    context_length: Option<i64>,
    max_output_tokens: Option<i64>,
    capabilities_json: Option<String>,
    family: Option<String>,
    input_modalities_json: Option<String>,
    output_modalities_json: Option<String>,
    model_type: String,
    target_format: String,
}

#[inline]
fn contains_ci(haystack: &str, needle_lower: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle_lower.as_bytes();
    if n.is_empty() {
        return true;
    }
    h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

#[inline]
fn has_video_modality(row: &SyncCapRow) -> bool {
    row.modalities_input
        .as_deref()
        .is_some_and(|s| contains_ci(s, "\"video\""))
        || row
            .modalities_output
            .as_deref()
            .is_some_and(|s| contains_ci(s, "\"video\""))
}

#[inline]
fn has_any_capability(row: &SyncCapRow) -> bool {
    row.vision.is_some()
        || row.tool_call.is_some()
        || row.reasoning.is_some()
        || row.structured_output.is_some()
        || has_video_modality(row)
}

fn pick_best<'a, F>(rows: &'a [SyncCapRow], provider_id: &str, pred: F) -> Option<&'a SyncCapRow>
where
    F: Fn(&SyncCapRow) -> bool,
{
    let mut fallback: Option<&'a SyncCapRow> = None;
    for row in rows {
        if !pred(row) {
            continue;
        }
        if row.provider_id == provider_id {
            return Some(row);
        }
        if fallback.is_none() {
            fallback = Some(row);
        }
    }
    fallback
}

/// Apply an RFC 7396 JSON merge patch matching SQLite's `json_patch`.
fn patch_capabilities_json(model: &ModelRow, sync_row: &SyncCapRow) -> Option<String> {
    let mut map = model
        .capabilities_json
        .as_deref()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok())
        .and_then(|v| match v {
            serde_json::Value::Object(m) => Some(m),
            _ => None,
        })
        .unwrap_or_default();

    let video = if has_video_modality(sync_row) {
        Some(1i64)
    } else {
        None
    };

    for (key, val) in [
        ("vision", sync_row.vision),
        ("tool_calling", sync_row.tool_call),
        ("reasoning", sync_row.reasoning),
        ("structured_output", sync_row.structured_output),
        ("video", video),
    ] {
        match val {
            Some(v) => {
                map.insert(key.to_string(), serde_json::Value::from(v));
            }
            None => {
                map.remove(key);
            }
        }
    }
    // A normalized match may come from another provider (or a non-free alias)
    // and omit reasoning or explicitly disable it. Keep the OpenCode contract.
    if is_opencode_muse_ember(&model.provider_id, &model.model_id)
        || is_opencode_subq_savant(&model.provider_id, &model.model_id)
    {
        map.insert("reasoning".into(), serde_json::Value::Bool(true));
    }

    serde_json::to_string(&serde_json::Value::Object(map)).ok()
}

fn infer_enriched_model_type(norm: &str, rows: &[SyncCapRow], current: &str) -> String {
    let has_embed_mod = rows
        .iter()
        .any(|s| s.modalities_output.as_deref() == Some(r#"["embedding"]"#));
    if contains_ci(norm, "embed") || contains_ci(norm, "bge-") || has_embed_mod {
        return "embedding".to_string();
    }

    let has_video_only = rows.iter().any(|s| {
        s.modalities_output
            .as_deref()
            .is_some_and(|o| contains_ci(o, "\"video\"") && !contains_ci(o, "\"text\""))
    });
    if has_video_only {
        return "video".to_string();
    }

    let has_image_mod = rows
        .iter()
        .any(|s| s.modalities_output.as_deref() == Some(r#"["image"]"#));
    let image_candidate = contains_ci(norm, "dall-e")
        || contains_ci(norm, "sdxl")
        || contains_ci(norm, "stable-diffusion")
        || contains_ci(norm, "midjourney")
        || has_image_mod;
    let image_excluded = contains_ci(norm, "gemini")
        || contains_ci(norm, "gpt-")
        || contains_ci(norm, "claude")
        || contains_ci(norm, "diffusiongemma");
    if image_candidate && !image_excluded {
        return "image".to_string();
    }

    let has_audio_only = rows.iter().any(|s| {
        s.modalities_output.as_deref() == Some(r#"["audio"]"#)
            && !s
                .modalities_input
                .as_deref()
                .is_some_and(|i| contains_ci(i, "\"text\""))
    });
    let audio_candidate = contains_ci(norm, "whisper")
        || contains_ci(norm, "tts")
        || contains_ci(norm, "elevenlabs")
        || contains_ci(norm, "melotts")
        || has_audio_only;
    let audio_excluded = contains_ci(norm, "gemini")
        || contains_ci(norm, "gpt-")
        || contains_ci(norm, "claude")
        || contains_ci(norm, "qwen");
    if audio_candidate && !audio_excluded {
        return "audio".to_string();
    }

    let chat_candidate = contains_ci(norm, "gemini")
        || contains_ci(norm, "gpt-")
        || contains_ci(norm, "claude")
        || contains_ci(norm, "qwen")
        || contains_ci(norm, "llama")
        || contains_ci(norm, "mistral")
        || contains_ci(norm, "deepseek")
        || contains_ci(norm, "gemma");
    let chat_excluded = contains_ci(norm, "whisper")
        || contains_ci(norm, "tts")
        || contains_ci(norm, "dall-e")
        || contains_ci(norm, "imagen");
    if chat_candidate && !chat_excluded {
        return "chat".to_string();
    }

    current.to_string()
}

type SyncIndex = (
    HashMap<String, Vec<SyncCapRow>>,
    HashMap<(String, String), String>,
);

fn load_sync_index(conn: &Connection) -> Result<SyncIndex> {
    let mut by_norm: HashMap<String, Vec<SyncCapRow>> = HashMap::new();
    let mut routing_by_exact: HashMap<(String, String), String> = HashMap::new();

    let mut stmt = conn
        .prepare_cached(
            "SELECT provider_id, model_id, model_id_normalized,                     context_length, max_output_tokens,                     vision, tool_call, reasoning, structured_output,                     modalities_input, modalities_output, family, routing_format              FROM model_capabilities_sync",
        )
        .map_err(openproxy_db::error::map_db_error)?;

    let mut rows = stmt.query([]).map_err(openproxy_db::error::map_db_error)?;
    while let Some(row) = rows.next().map_err(openproxy_db::error::map_db_error)? {
        let provider_id: String = row.get(0).map_err(openproxy_db::error::map_db_error)?;
        let model_id: String = row.get(1).map_err(openproxy_db::error::map_db_error)?;
        let norm: Option<String> = row.get(2).map_err(openproxy_db::error::map_db_error)?;
        let routing_format: Option<String> =
            row.get(12).map_err(openproxy_db::error::map_db_error)?;

        if matches!(provider_id.as_str(), "opencode-zen" | "opencode-go")
            && let Some(rf) = routing_format
        {
            routing_by_exact
                .entry((provider_id.clone(), model_id))
                .or_insert(rf);
        }

        if let Some(norm_key) = norm {
            let cap = row_to_sync_cap_row(row, provider_id, 3)
                .map_err(openproxy_db::error::map_db_error)?;
            by_norm.entry(norm_key).or_default().push(cap);
        }
    }

    Ok((by_norm, routing_by_exact))
}

const MODEL_ROW_SELECT: &str = "SELECT provider_id, model_id, custom, model_id_normalized, context_length, max_output_tokens, capabilities_json, family, input_modalities_json, output_modalities_json, model_type, target_format FROM models";

fn row_to_sync_cap_row(
    row: &rusqlite::Row<'_>,
    provider_id: String,
    offset: usize,
) -> rusqlite::Result<SyncCapRow> {
    Ok(SyncCapRow {
        provider_id,
        context_length: row.get(offset)?,
        max_output_tokens: row.get(offset + 1)?,
        vision: row.get(offset + 2)?,
        tool_call: row.get(offset + 3)?,
        reasoning: row.get(offset + 4)?,
        structured_output: row.get(offset + 5)?,
        modalities_input: row.get(offset + 6)?,
        modalities_output: row.get(offset + 7)?,
        family: row.get(offset + 8)?,
    })
}

fn row_to_model_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ModelRow> {
    Ok(ModelRow {
        provider_id: row.get(0)?,
        model_id: row.get(1)?,
        custom: row.get(2)?,
        model_id_normalized: row.get(3)?,
        context_length: row.get(4)?,
        max_output_tokens: row.get(5)?,
        capabilities_json: row.get(6)?,
        family: row.get(7)?,
        input_modalities_json: row.get(8)?,
        output_modalities_json: row.get(9)?,
        model_type: row.get(10)?,
        target_format: row.get(11)?,
    })
}

fn load_candidate_models(conn: &Connection) -> Result<Vec<ModelRow>> {
    let mut stmt = conn
        .prepare_cached(&format!("{MODEL_ROW_SELECT} WHERE model_id_normalized IS NOT NULL OR provider_id IN ('opencode-zen', 'opencode-go')"))
        .map_err(openproxy_db::error::map_db_error)?;

    let mut rows = stmt.query([]).map_err(openproxy_db::error::map_db_error)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().map_err(openproxy_db::error::map_db_error)? {
        out.push(row_to_model_row(row).map_err(openproxy_db::error::map_db_error)?);
    }
    Ok(out)
}

const ENRICH_UPDATE_SQL: &str = "UPDATE models SET     context_length = ?1,     max_output_tokens = ?2,     capabilities_json = ?3,     family = ?4,     input_modalities_json = ?5,     output_modalities_json = ?6,     model_type = ?7,     target_format = ?8  WHERE provider_id = ?9 AND model_id = ?10    AND (context_length IS NOT ?1         OR max_output_tokens IS NOT ?2         OR capabilities_json IS NOT ?3         OR family IS NOT ?4         OR input_modalities_json IS NOT ?5         OR output_modalities_json IS NOT ?6         OR model_type IS NOT ?7         OR target_format IS NOT ?8)";

/// Apply sync enrichment to a single model row.
///
/// Discovered rows (`custom == 0`) refresh all synced metadata fields.
/// Manual rows (`custom != 0`) only backfill `NULL` metadata/capability columns
/// and never overwrite explicit operator overrides or `model_type`.
fn apply_enrichment_to_model(
    m: &ModelRow,
    sync_rows: Option<&[SyncCapRow]>,
    routing_format: Option<&str>,
    update_stmt: &mut rusqlite::CachedStatement<'_>,
) -> Result<usize> {
    let mut new_ctx = m.context_length;
    let mut new_max_out = m.max_output_tokens;
    let mut new_caps = m.capabilities_json.clone();
    let mut new_family = m.family.clone();
    let mut new_in_mods = m.input_modalities_json.clone();
    let mut new_out_mods = m.output_modalities_json.clone();
    let mut new_model_type = m.model_type.clone();
    let mut new_target_format = m.target_format.clone();

    let is_custom = m.custom != 0;

    if let Some(norm) = m.model_id_normalized.as_deref()
        && let Some(sync_rows) = sync_rows
    {
        if (!is_custom || new_ctx.is_none())
            && let Some(best) = pick_best(sync_rows, &m.provider_id, |s| s.context_length.is_some())
        {
            new_ctx = best.context_length;
        }
        if (!is_custom || new_max_out.is_none())
            && let Some(best) =
                pick_best(sync_rows, &m.provider_id, |s| s.max_output_tokens.is_some())
        {
            new_max_out = best.max_output_tokens;
        }
        if (!is_custom || new_caps.is_none())
            && let Some(best) = pick_best(sync_rows, &m.provider_id, has_any_capability)
            && let Some(patched) = patch_capabilities_json(m, best)
        {
            new_caps = Some(patched);
        }
        if (!is_custom || new_family.is_none())
            && let Some(best) = pick_best(sync_rows, &m.provider_id, |s| s.family.is_some())
        {
            new_family = best.family.clone();
        }
        if (!is_custom || new_in_mods.is_none())
            && let Some(best) =
                pick_best(sync_rows, &m.provider_id, |s| s.modalities_input.is_some())
        {
            new_in_mods = best.modalities_input.clone();
        }
        if !is_custom || new_out_mods.is_none() {
            if contains_ci(norm, "embed") || contains_ci(norm, "bge-") {
                new_out_mods = Some(r#"["embedding"]"#.to_string());
            } else if let Some(best) =
                pick_best(sync_rows, &m.provider_id, |s| s.modalities_output.is_some())
            {
                new_out_mods = best.modalities_output.clone();
            }
        }
        if !is_custom {
            new_model_type = infer_enriched_model_type(norm, sync_rows, &m.model_type);
        }
    }

    if !is_custom && let Some(rf) = routing_format {
        new_target_format = rf.to_string();
    }

    let changed = new_ctx != m.context_length
        || new_max_out != m.max_output_tokens
        || new_caps != m.capabilities_json
        || new_family != m.family
        || new_in_mods != m.input_modalities_json
        || new_out_mods != m.output_modalities_json
        || new_model_type != m.model_type
        || new_target_format != m.target_format;

    if !changed {
        return Ok(0);
    }

    update_stmt
        .execute(params![
            new_ctx,
            new_max_out,
            new_caps,
            new_family,
            new_in_mods,
            new_out_mods,
            new_model_type,
            new_target_format,
            &m.provider_id,
            &m.model_id,
        ])
        .map_err(openproxy_db::error::map_db_error)
}

fn run_enrich_inner(conn: &Connection) -> Result<usize> {
    let (by_norm, routing_by_exact) = load_sync_index(conn)?;
    if by_norm.is_empty() && routing_by_exact.is_empty() {
        return Ok(0);
    }

    let models = load_candidate_models(conn)?;
    if models.is_empty() {
        return Ok(0);
    }

    let mut update_stmt = conn
        .prepare_cached(ENRICH_UPDATE_SQL)
        .map_err(openproxy_db::error::map_db_error)?;
    let mut touched = 0usize;

    for m in &models {
        let sync_rows = m
            .model_id_normalized
            .as_deref()
            .and_then(|norm| by_norm.get(norm))
            .map(Vec::as_slice);
        let routing_format = if matches!(m.provider_id.as_str(), "opencode-zen" | "opencode-go") {
            routing_by_exact
                .get(&(m.provider_id.clone(), m.model_id.clone()))
                .map(String::as_str)
        } else {
            None
        };
        touched += apply_enrichment_to_model(m, sync_rows, routing_format, &mut update_stmt)?;
    }

    Ok(touched)
}

/// Enrich a single `(provider_id, model_id)` row immediately from `model_capabilities_sync`
/// without scanning the full `models` table. Safe to call when `model_capabilities_sync`
/// does not exist yet (returns `Ok(0)`).
pub fn enrich_single_model_from_sync(
    conn: &Connection,
    provider_id: &str,
    model_id: &str,
) -> Result<usize> {
    let mut model_stmt = conn
        .prepare_cached(&format!(
            "{MODEL_ROW_SELECT} WHERE provider_id = ?1 AND model_id = ?2"
        ))
        .map_err(openproxy_db::error::map_db_error)?;

    let mut model_rows = model_stmt
        .query(params![provider_id, model_id])
        .map_err(openproxy_db::error::map_db_error)?;
    let Some(row) = model_rows
        .next()
        .map_err(openproxy_db::error::map_db_error)?
    else {
        return Ok(0);
    };
    let model = row_to_model_row(row).map_err(openproxy_db::error::map_db_error)?;
    drop(model_rows);

    let Some(norm) = model.model_id_normalized.as_deref() else {
        return Ok(0);
    };

    let sync_stmt = conn.prepare_cached(
        "SELECT provider_id, context_length, max_output_tokens,                 vision, tool_call, reasoning, structured_output,                 modalities_input, modalities_output, family          FROM model_capabilities_sync          WHERE model_id_normalized = ?1",
    );
    let mut sync_stmt = match sync_stmt {
        Ok(stmt) => stmt,
        Err(rusqlite::Error::SqliteFailure(_, Some(ref msg))) if msg.contains("no such table") => {
            return Ok(0);
        }
        Err(e) => return Err(openproxy_db::error::map_db_error(e)),
    };

    let mut sync_rows_iter = sync_stmt
        .query(params![norm])
        .map_err(openproxy_db::error::map_db_error)?;
    let mut sync_rows = Vec::new();
    while let Some(r) = sync_rows_iter
        .next()
        .map_err(openproxy_db::error::map_db_error)?
    {
        let sync_provider_id: String = r.get(0).map_err(openproxy_db::error::map_db_error)?;
        sync_rows.push(
            row_to_sync_cap_row(r, sync_provider_id, 1)
                .map_err(openproxy_db::error::map_db_error)?,
        );
    }
    drop(sync_rows_iter);

    if sync_rows.is_empty() {
        return Ok(0);
    }

    let mut update_stmt = conn
        .prepare_cached(ENRICH_UPDATE_SQL)
        .map_err(openproxy_db::error::map_db_error)?;
    apply_enrichment_to_model(&model, Some(&sync_rows), None, &mut update_stmt)
}

/// After a sync, refresh `models.context_length`, `max_output_tokens`,
/// `capabilities_json`, metadata, and routing formats from `model_capabilities_sync`
/// in a single transaction with one sequential preload instead of correlated subqueries.
pub fn enrich_models_from_sync(conn: &Connection) -> Result<usize> {
    backfill_model_id_normalized(conn)?;
    let is_in_tx = !conn.is_autocommit();
    if !is_in_tx {
        conn.execute("BEGIN", ())
            .map_err(openproxy_db::error::map_db_error)?;
    }

    match run_enrich_inner(conn) {
        Ok(touched) => {
            if !is_in_tx {
                conn.execute("COMMIT", ())
                    .map_err(openproxy_db::error::map_db_error)?;
            }
            Ok(touched)
        }
        Err(e) => {
            if !is_in_tx {
                let _ = conn.execute("ROLLBACK", ());
            }
            Err(e)
        }
    }
}
