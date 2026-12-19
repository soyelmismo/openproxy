//! Ingestion and database upsert for models.dev API payloads.

use super::provider_map::resolve_provider_target_ids;
use super::upsert_fields::{LenientModelSeed, LenientOptStr, ModelsDevModel};
use crate::error::{CoreError, Result};
use openproxy_adapters::adapters::opencode_common::{
    is_opencode_muse_ember, is_opencode_subq_savant,
};
use rusqlite::Connection;
use serde::de::{DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use std::borrow::Cow;
use std::fmt;

/// Translate a models.dev `provider.npm` (or the model-level one) to a
/// `TargetFormat`, matching the canonical npm packages of the OpenCode and AI SDK
/// ecosystem: `*anthropic` → Anthropic, `*google*` → Gemini, `@ai-sdk/openai` →
/// Responses, `@ai-sdk/openai-compatible` → Openai.
pub fn resolve_routing_format(
    model_npm: Option<&str>,
    provider_npm: Option<&str>,
) -> Option<openproxy_types::TargetFormat> {
    let npm = model_npm.or(provider_npm)?;
    let lower = npm.to_ascii_lowercase();
    if lower.ends_with("anthropic") {
        Some(openproxy_types::TargetFormat::Anthropic)
    } else if lower.contains("google") {
        Some(openproxy_types::TargetFormat::Gemini)
    } else if lower.ends_with("openai") || lower == "@ai-sdk/openai" {
        Some(openproxy_types::TargetFormat::Responses)
    } else if lower.contains("openai-compatible") {
        Some(openproxy_types::TargetFormat::Openai)
    } else {
        None
    }
}

fn serialize_modalities(mods: &[Cow<'_, str>]) -> Cow<'static, str> {
    match mods {
        [a] if a == "text" => Cow::Borrowed(r#"["text"]"#),
        [a] if a == "image" => Cow::Borrowed(r#"["image"]"#),
        [a] if a == "audio" => Cow::Borrowed(r#"["audio"]"#),
        [a, b] if a == "text" && b == "image" => Cow::Borrowed(r#"["text","image"]"#),
        [a, b] if a == "image" && b == "text" => Cow::Borrowed(r#"["image","text"]"#),
        [a, b] if a == "text" && b == "audio" => Cow::Borrowed(r#"["text","audio"]"#),
        [a, b, c] if a == "text" && b == "image" && c == "pdf" => {
            Cow::Borrowed(r#"["text","image","pdf"]"#)
        }
        [a, b, c] if a == "text" && b == "image" && c == "audio" => {
            Cow::Borrowed(r#"["text","image","audio"]"#)
        }
        [a, b, c, d] if a == "text" && b == "image" && c == "audio" && d == "video" => {
            Cow::Borrowed(r#"["text","image","audio","video"]"#)
        }
        _ => Cow::Owned(serde_json::to_string(mods).unwrap_or_else(|_| "{}".to_string())),
    }
}

fn upsert_single_model(
    stmt: &mut rusqlite::Statement<'_>,
    model: &ModelsDevModel<'_>,
    all_ids: &[&str],
    provider_npm: Option<&str>,
) -> Result<usize> {
    let model_id = model.id.as_ref();
    let mod_in = model.modalities_input.as_deref().map(serialize_modalities);
    let mod_out = model.modalities_output.as_deref().map(serialize_modalities);
    let is_vision = model
        .modalities_input
        .as_deref()
        .map(|inputs| inputs.iter().any(|s| s == "image"));

    let normalized = crate::model_normalize::normalize_model_id(model_id);
    let pricing_key = crate::pricing::catalog_model_key(model_id);
    let format = resolve_routing_format(model.provider_npm.as_deref(), provider_npm);

    let mut count = 0;
    for our_id in all_ids {
        // A partial feed can fall back to the provider-wide openai-compatible
        // npm. The DB discovery path uses this exact cache as a routing override.
        let (routing_format, reasoning) = if is_opencode_muse_ember(our_id, model_id)
            || is_opencode_subq_savant(our_id, model_id)
        {
            (Some(openproxy_types::TargetFormat::Responses), Some(true))
        } else {
            (format, model.reasoning)
        };
        stmt.execute(rusqlite::params![
            our_id,
            model_id,
            model.context,
            model.max_output,
            model.input_price,
            model.output_price,
            model.cached_price,
            model.tool_call.map(i64::from),
            reasoning.map(i64::from),
            is_vision.map(i64::from),
            model.structured_output.map(i64::from),
            mod_in.as_deref(),
            mod_out.as_deref(),
            model.family.as_deref(),
            model.status.as_deref(),
            &normalized,
            routing_format.map(|f| f.as_str()),
            &pricing_key,
        ])
        .map_err(openproxy_db::error::map_db_error)?;
        count += 1;
    }

    Ok(count)
}

macro_rules! ignore_non_map {
    ($val:ty, $default:expr) => {
        fn visit_bool<E: serde::de::Error>(self, _: bool) -> std::result::Result<$val, E> {
            Ok($default)
        }
        fn visit_i64<E: serde::de::Error>(self, _: i64) -> std::result::Result<$val, E> {
            Ok($default)
        }
        fn visit_u64<E: serde::de::Error>(self, _: u64) -> std::result::Result<$val, E> {
            Ok($default)
        }
        fn visit_f64<E: serde::de::Error>(self, _: f64) -> std::result::Result<$val, E> {
            Ok($default)
        }
        fn visit_str<E: serde::de::Error>(self, _: &str) -> std::result::Result<$val, E> {
            Ok($default)
        }
        fn visit_unit<E: serde::de::Error>(self) -> std::result::Result<$val, E> {
            Ok($default)
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> std::result::Result<$val, A::Error> {
            while seq.next_element::<IgnoredAny>()?.is_some() {}
            Ok($default)
        }
    };
}

struct ModelsStreamSeed<'a, 'stmt> {
    stmt: &'a mut rusqlite::Statement<'stmt>,
    all_ids: &'a [&'a str],
    provider_npm: Option<&'a str>,
    db_error: &'a mut Option<CoreError>,
}

impl<'de> DeserializeSeed<'de> for ModelsStreamSeed<'_, '_> {
    type Value = usize;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> std::result::Result<usize, D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for ModelsStreamSeed<'_, '_> {
    type Value = usize;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a models map")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> std::result::Result<usize, A::Error> {
        let mut count = 0usize;
        while map.next_key::<IgnoredAny>()?.is_some() {
            let Some(model) = map.next_value_seed(LenientModelSeed)? else {
                continue;
            };
            match upsert_single_model(self.stmt, &model, self.all_ids, self.provider_npm) {
                Ok(n) => count += n,
                Err(e) => {
                    *self.db_error = Some(e);
                    return Err(serde::de::Error::custom("db upsert failed"));
                }
            }
        }
        Ok(count)
    }
    ignore_non_map!(usize, 0);
}

struct ModelsCollectSeed;
impl<'de> DeserializeSeed<'de> for ModelsCollectSeed {
    type Value = Vec<ModelsDevModel<'de>>;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> std::result::Result<Self::Value, D::Error> {
        d.deserialize_any(self)
    }
}
impl<'de> Visitor<'de> for ModelsCollectSeed {
    type Value = Vec<ModelsDevModel<'de>>;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a models map")
    }
    fn visit_map<A: MapAccess<'de>>(
        self,
        mut map: A,
    ) -> std::result::Result<Self::Value, A::Error> {
        let mut models = Vec::new();
        while map.next_key::<IgnoredAny>()?.is_some() {
            if let Some(model) = map.next_value_seed(LenientModelSeed)? {
                models.push(model);
            }
        }
        Ok(models)
    }
    ignore_non_map!(Self::Value, Vec::new());
}

struct ProviderSeed<'a, 'stmt> {
    stmt: &'a mut rusqlite::Statement<'stmt>,
    ext_id: &'a str,
    db_error: &'a mut Option<CoreError>,
}

impl<'de> DeserializeSeed<'de> for ProviderSeed<'_, '_> {
    type Value = usize;
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> std::result::Result<usize, D::Error> {
        d.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for ProviderSeed<'_, '_> {
    type Value = usize;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a provider object")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> std::result::Result<usize, A::Error> {
        let all_ids = resolve_provider_target_ids(self.ext_id);
        let mut provider_npm: Option<Cow<'de, str>> = None;
        let mut seen_npm = false;
        let mut count = 0usize;
        let mut deferred_models: Vec<ModelsDevModel<'de>> = Vec::new();

        while let Some(key) = map.next_key::<Cow<'de, str>>()? {
            match key.as_ref() {
                "npm" => {
                    provider_npm = map.next_value_seed(LenientOptStr)?;
                    seen_npm = true;
                }
                "models" => {
                    if seen_npm {
                        count += map.next_value_seed(ModelsStreamSeed {
                            stmt: self.stmt,
                            all_ids: &all_ids,
                            provider_npm: provider_npm.as_deref(),
                            db_error: self.db_error,
                        })?;
                    } else {
                        deferred_models = map.next_value_seed(ModelsCollectSeed)?;
                    }
                }
                _ => {
                    let _ = map.next_value::<IgnoredAny>()?;
                }
            }
        }

        if !deferred_models.is_empty() {
            for model in &deferred_models {
                match upsert_single_model(self.stmt, model, &all_ids, provider_npm.as_deref()) {
                    Ok(n) => count += n,
                    Err(e) => {
                        *self.db_error = Some(e);
                        return Err(serde::de::Error::custom("db upsert failed"));
                    }
                }
            }
        }

        Ok(count)
    }
    ignore_non_map!(usize, 0);
}

struct RootVisitor<'a, 'stmt> {
    stmt: &'a mut rusqlite::Statement<'stmt>,
    db_error: &'a mut Option<CoreError>,
}

impl<'de> Visitor<'de> for RootVisitor<'_, '_> {
    type Value = usize;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a top-level models.dev providers object")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> std::result::Result<usize, A::Error> {
        let mut total = 0usize;
        while let Some(ext_id) = map.next_key::<Cow<'de, str>>()? {
            total += map.next_value_seed(ProviderSeed {
                stmt: self.stmt,
                ext_id: ext_id.as_ref(),
                db_error: self.db_error,
            })?;
        }
        Ok(total)
    }
}

fn prepare_upsert_capabilities_stmt(conn: &Connection) -> Result<rusqlite::Statement<'_>> {
    conn.prepare(
        "INSERT INTO model_capabilities_sync \
         (provider_id, model_id, context_length, max_output_tokens, \
          pricing_input_per_1m, pricing_output_per_1m, pricing_cached_per_1m, \
          tool_call, reasoning, vision, structured_output, \
          modalities_input, modalities_output, family, status, \
          model_id_normalized, routing_format, pricing_model_key) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18) \
         ON CONFLICT(provider_id, model_id) DO UPDATE SET \
          context_length       = coalesce(excluded.context_length,       model_capabilities_sync.context_length),\
          max_output_tokens    = coalesce(excluded.max_output_tokens,    model_capabilities_sync.max_output_tokens),\
          pricing_input_per_1m = coalesce(excluded.pricing_input_per_1m, model_capabilities_sync.pricing_input_per_1m),\
          pricing_output_per_1m= coalesce(excluded.pricing_output_per_1m,model_capabilities_sync.pricing_output_per_1m),\
          pricing_cached_per_1m= coalesce(excluded.pricing_cached_per_1m,model_capabilities_sync.pricing_cached_per_1m),\
          tool_call     = coalesce(excluded.tool_call,     model_capabilities_sync.tool_call),\
          reasoning     = coalesce(excluded.reasoning,     model_capabilities_sync.reasoning),\
          vision        = coalesce(excluded.vision,        model_capabilities_sync.vision),\
          structured_output = coalesce(excluded.structured_output, model_capabilities_sync.structured_output),\
          modalities_input  = coalesce(excluded.modalities_input,  model_capabilities_sync.modalities_input),\
          modalities_output = coalesce(excluded.modalities_output, model_capabilities_sync.modalities_output),\
          family        = coalesce(excluded.family,        model_capabilities_sync.family),\
          status        = coalesce(excluded.status,        model_capabilities_sync.status),\
          model_id_normalized = coalesce(excluded.model_id_normalized, model_capabilities_sync.model_id_normalized),\
          routing_format = coalesce(excluded.routing_format, model_capabilities_sync.routing_format),\
          pricing_model_key = excluded.pricing_model_key,\
          fetched_at    = strftime('%Y-%m-%dT%H:%M:%SZ','now') \
         WHERE coalesce(excluded.context_length, model_capabilities_sync.context_length) IS NOT model_capabilities_sync.context_length \
            OR coalesce(excluded.max_output_tokens, model_capabilities_sync.max_output_tokens) IS NOT model_capabilities_sync.max_output_tokens \
            OR coalesce(excluded.pricing_input_per_1m, model_capabilities_sync.pricing_input_per_1m) IS NOT model_capabilities_sync.pricing_input_per_1m \
            OR coalesce(excluded.pricing_output_per_1m, model_capabilities_sync.pricing_output_per_1m) IS NOT model_capabilities_sync.pricing_output_per_1m \
            OR coalesce(excluded.pricing_cached_per_1m, model_capabilities_sync.pricing_cached_per_1m) IS NOT model_capabilities_sync.pricing_cached_per_1m \
            OR coalesce(excluded.tool_call, model_capabilities_sync.tool_call) IS NOT model_capabilities_sync.tool_call \
            OR coalesce(excluded.reasoning, model_capabilities_sync.reasoning) IS NOT model_capabilities_sync.reasoning \
            OR coalesce(excluded.vision, model_capabilities_sync.vision) IS NOT model_capabilities_sync.vision \
            OR coalesce(excluded.structured_output, model_capabilities_sync.structured_output) IS NOT model_capabilities_sync.structured_output \
            OR coalesce(excluded.modalities_input, model_capabilities_sync.modalities_input) IS NOT model_capabilities_sync.modalities_input \
            OR coalesce(excluded.modalities_output, model_capabilities_sync.modalities_output) IS NOT model_capabilities_sync.modalities_output \
            OR coalesce(excluded.family, model_capabilities_sync.family) IS NOT model_capabilities_sync.family \
            OR coalesce(excluded.status, model_capabilities_sync.status) IS NOT model_capabilities_sync.status \
            OR coalesce(excluded.model_id_normalized, model_capabilities_sync.model_id_normalized) IS NOT model_capabilities_sync.model_id_normalized \
            OR coalesce(excluded.routing_format, model_capabilities_sync.routing_format) IS NOT model_capabilities_sync.routing_format \
            OR excluded.pricing_model_key IS NOT model_capabilities_sync.pricing_model_key",
    )
    .map_err(openproxy_db::error::map_db_error)
}

fn commit_or_rollback(conn: &Connection, is_in_tx: bool, result: Result<usize>) -> Result<usize> {
    match result {
        Ok(t) => {
            if !is_in_tx {
                conn.execute("COMMIT", ())
                    .map_err(openproxy_db::error::map_db_error)?;
            }
            Ok(t)
        }
        Err(e) => {
            if !is_in_tx {
                let _ = conn.execute("ROLLBACK", ());
            }
            Err(e)
        }
    }
}

/// Map and upsert a models.dev payload in streaming fashion without materializing
/// an intermediate `serde_json::Value` tree. The caller passes already-fetched
/// bytes so `&Connection` is never held across an async boundary.
pub fn upsert_models_dev(body: &[u8], conn: &Connection) -> Result<usize> {
    let is_in_tx = !conn.is_autocommit();
    if !is_in_tx {
        conn.execute("BEGIN", ())
            .map_err(openproxy_db::error::map_db_error)?;
    }

    let result = (|| -> Result<usize> {
        let mut stmt = prepare_upsert_capabilities_stmt(conn)?;
        let mut db_error: Option<CoreError> = None;
        let mut deserializer = serde_json::Deserializer::from_slice(body);
        let parse_res = deserializer.deserialize_map(RootVisitor {
            stmt: &mut stmt,
            db_error: &mut db_error,
        });
        if let Some(err) = db_error {
            return Err(err);
        }
        let total = parse_res.map_err(|e| CoreError::Parse(format!("models.dev parse: {e}")))?;
        deserializer
            .end()
            .map_err(|e| CoreError::Parse(format!("models.dev parse: {e}")))?;
        Ok(total)
    })();

    commit_or_rollback(conn, is_in_tx, result)
}
