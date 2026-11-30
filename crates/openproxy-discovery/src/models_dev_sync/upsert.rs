//! Ingestion and database upsert for models.dev API payloads.

use super::provider_map::resolve_provider_target_ids;
use crate::error::{CoreError, Result};
use rusqlite::Connection;
use serde::Deserialize;
use serde::de::{DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use std::borrow::Cow;
use std::fmt;

#[derive(Debug, Deserialize)]
struct ModelsDevModelProvider<'a> {
    #[serde(borrow)]
    npm: Option<Cow<'a, str>>,
}

#[derive(Debug, Deserialize)]
struct ModelsDevModel<'a> {
    #[serde(borrow)]
    id: Option<Cow<'a, str>>,
    tool_call: Option<bool>,
    reasoning: Option<bool>,
    structured_output: Option<bool>,
    limit: Option<ModelsDevLimit>,
    cost: Option<ModelsDevCost>,
    #[serde(borrow)]
    modalities: Option<ModelsDevModalities<'a>>,
    #[serde(borrow)]
    family: Option<Cow<'a, str>>,
    #[serde(borrow)]
    status: Option<Cow<'a, str>>,
    #[serde(borrow)]
    provider: Option<ModelsDevModelProvider<'a>>,
}

#[derive(Debug, Deserialize)]
struct ModelsDevLimit {
    context: Option<i64>,
    output: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct ModelsDevCost {
    input: Option<f64>,
    output: Option<f64>,
    cache_read: Option<f64>,
}

#[derive(Debug, Deserialize)]
struct ModelsDevModalities<'a> {
    #[serde(borrow)]
    input: Option<Vec<Cow<'a, str>>>,
    #[serde(borrow)]
    output: Option<Vec<Cow<'a, str>>>,
}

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
    let Some(model_id) = model.id.as_deref() else {
        return Ok(0);
    };

    let context = model.limit.as_ref().and_then(|l| l.context);
    let max_output = model.limit.as_ref().and_then(|l| l.output);
    let input_price = model.cost.as_ref().and_then(|c| c.input);
    let output_price = model.cost.as_ref().and_then(|c| c.output);
    let cached_price = model.cost.as_ref().and_then(|c| c.cache_read);

    let mod_in = model
        .modalities
        .as_ref()
        .and_then(|m| m.input.as_deref())
        .map(serialize_modalities);
    let mod_out = model
        .modalities
        .as_ref()
        .and_then(|m| m.output.as_deref())
        .map(serialize_modalities);
    let is_vision = model
        .modalities
        .as_ref()
        .and_then(|m| m.input.as_deref())
        .map(|inputs| inputs.iter().any(|s| s == "image"));

    let normalized = crate::model_normalize::normalize_model_id(model_id);
    let pricing_key = crate::pricing::catalog_model_key(model_id);
    let routing_format: Option<&'static str> = resolve_routing_format(
        model.provider.as_ref().and_then(|p| p.npm.as_deref()),
        provider_npm,
    )
    .map(|f| f.as_str());

    let mut count = 0;

    for our_id in all_ids {
        stmt.execute(rusqlite::params![
            our_id,
            model_id,
            context,
            max_output,
            input_price,
            output_price,
            cached_price,
            model.tool_call.map(i64::from),
            model.reasoning.map(i64::from),
            is_vision.map(i64::from),
            model.structured_output.map(i64::from),
            mod_in.as_deref(),
            mod_out.as_deref(),
            model.family.as_deref(),
            model.status.as_deref(),
            &normalized,
            routing_format,
            &pricing_key,
        ])
        .map_err(openproxy_db::error::map_db_error)?;
        count += 1;
    }

    Ok(count)
}

struct ModelsStreamSeed<'a, 'stmt> {
    stmt: &'a mut rusqlite::Statement<'stmt>,
    all_ids: &'a [&'a str],
    provider_npm: Option<&'a str>,
    db_error: &'a mut Option<CoreError>,
}

impl<'de> DeserializeSeed<'de> for ModelsStreamSeed<'_, '_> {
    type Value = usize;

    fn deserialize<D: Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> std::result::Result<usize, D::Error> {
        deserializer.deserialize_any(self)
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
            let raw = map.next_value::<&'de serde_json::value::RawValue>()?;
            let Ok(Some(model)) = serde_json::from_str::<Option<ModelsDevModel<'de>>>(raw.get())
            else {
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

    fn visit_bool<E: serde::de::Error>(self, _v: bool) -> std::result::Result<usize, E> {
        Ok(0)
    }
    fn visit_i64<E: serde::de::Error>(self, _v: i64) -> std::result::Result<usize, E> {
        Ok(0)
    }
    fn visit_u64<E: serde::de::Error>(self, _v: u64) -> std::result::Result<usize, E> {
        Ok(0)
    }
    fn visit_f64<E: serde::de::Error>(self, _v: f64) -> std::result::Result<usize, E> {
        Ok(0)
    }
    fn visit_str<E: serde::de::Error>(self, _v: &str) -> std::result::Result<usize, E> {
        Ok(0)
    }
    fn visit_unit<E: serde::de::Error>(self) -> std::result::Result<usize, E> {
        Ok(0)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> std::result::Result<usize, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(0)
    }
}

struct ModelsCollectSeed;

impl<'de> DeserializeSeed<'de> for ModelsCollectSeed {
    type Value = Vec<ModelsDevModel<'de>>;

    fn deserialize<D: Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> std::result::Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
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
            let raw = map.next_value::<&'de serde_json::value::RawValue>()?;
            let Ok(Some(model)) = serde_json::from_str::<Option<ModelsDevModel<'de>>>(raw.get())
            else {
                continue;
            };
            models.push(model);
        }
        Ok(models)
    }

    fn visit_bool<E: serde::de::Error>(self, _v: bool) -> std::result::Result<Self::Value, E> {
        Ok(Vec::new())
    }
    fn visit_i64<E: serde::de::Error>(self, _v: i64) -> std::result::Result<Self::Value, E> {
        Ok(Vec::new())
    }
    fn visit_u64<E: serde::de::Error>(self, _v: u64) -> std::result::Result<Self::Value, E> {
        Ok(Vec::new())
    }
    fn visit_f64<E: serde::de::Error>(self, _v: f64) -> std::result::Result<Self::Value, E> {
        Ok(Vec::new())
    }
    fn visit_str<E: serde::de::Error>(self, _v: &str) -> std::result::Result<Self::Value, E> {
        Ok(Vec::new())
    }
    fn visit_unit<E: serde::de::Error>(self) -> std::result::Result<Self::Value, E> {
        Ok(Vec::new())
    }
    fn visit_seq<A: SeqAccess<'de>>(
        self,
        mut seq: A,
    ) -> std::result::Result<Self::Value, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(Vec::new())
    }
}

/// Lenient string deserializer that returns `None` for any non-string JSON value
/// (null, number, bool, array, object) instead of aborting deserialization.
struct LenientOptStr<'de>(Option<Cow<'de, str>>);

impl<'de> Deserialize<'de> for LenientOptStr<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct LenientOptStrVisitor;

        impl<'de> Visitor<'de> for LenientOptStrVisitor {
            type Value = LenientOptStr<'de>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an optional string or any ignored JSON value")
            }

            fn visit_borrowed_str<E: serde::de::Error>(
                self,
                v: &'de str,
            ) -> std::result::Result<Self::Value, E> {
                Ok(LenientOptStr(Some(Cow::Borrowed(v))))
            }

            fn visit_str<E: serde::de::Error>(
                self,
                v: &str,
            ) -> std::result::Result<Self::Value, E> {
                Ok(LenientOptStr(Some(Cow::Owned(v.to_owned()))))
            }

            fn visit_string<E: serde::de::Error>(
                self,
                v: String,
            ) -> std::result::Result<Self::Value, E> {
                Ok(LenientOptStr(Some(Cow::Owned(v))))
            }

            fn visit_bool<E: serde::de::Error>(
                self,
                _v: bool,
            ) -> std::result::Result<Self::Value, E> {
                Ok(LenientOptStr(None))
            }

            fn visit_i64<E: serde::de::Error>(
                self,
                _v: i64,
            ) -> std::result::Result<Self::Value, E> {
                Ok(LenientOptStr(None))
            }

            fn visit_u64<E: serde::de::Error>(
                self,
                _v: u64,
            ) -> std::result::Result<Self::Value, E> {
                Ok(LenientOptStr(None))
            }

            fn visit_f64<E: serde::de::Error>(
                self,
                _v: f64,
            ) -> std::result::Result<Self::Value, E> {
                Ok(LenientOptStr(None))
            }

            fn visit_unit<E: serde::de::Error>(self) -> std::result::Result<Self::Value, E> {
                Ok(LenientOptStr(None))
            }

            fn visit_none<E: serde::de::Error>(self) -> std::result::Result<Self::Value, E> {
                Ok(LenientOptStr(None))
            }

            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(LenientOptStr(None))
            }

            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(LenientOptStr(None))
            }
        }

        deserializer.deserialize_any(LenientOptStrVisitor)
    }
}

struct ProviderSeed<'a, 'stmt> {
    stmt: &'a mut rusqlite::Statement<'stmt>,
    ext_id: &'a str,
    db_error: &'a mut Option<CoreError>,
}

impl<'de> DeserializeSeed<'de> for ProviderSeed<'_, '_> {
    type Value = usize;

    fn deserialize<D: Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> std::result::Result<usize, D::Error> {
        deserializer.deserialize_any(self)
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
                    provider_npm = map.next_value::<LenientOptStr<'de>>()?.0;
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

    fn visit_bool<E: serde::de::Error>(self, _v: bool) -> std::result::Result<usize, E> {
        Ok(0)
    }
    fn visit_i64<E: serde::de::Error>(self, _v: i64) -> std::result::Result<usize, E> {
        Ok(0)
    }
    fn visit_u64<E: serde::de::Error>(self, _v: u64) -> std::result::Result<usize, E> {
        Ok(0)
    }
    fn visit_f64<E: serde::de::Error>(self, _v: f64) -> std::result::Result<usize, E> {
        Ok(0)
    }
    fn visit_str<E: serde::de::Error>(self, _v: &str) -> std::result::Result<usize, E> {
        Ok(0)
    }
    fn visit_unit<E: serde::de::Error>(self) -> std::result::Result<usize, E> {
        Ok(0)
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> std::result::Result<usize, A::Error> {
        while seq.next_element::<IgnoredAny>()?.is_some() {}
        Ok(0)
    }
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
          fetched_at    = strftime('%Y-%m-%dT%H:%M:%SZ','now')",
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
