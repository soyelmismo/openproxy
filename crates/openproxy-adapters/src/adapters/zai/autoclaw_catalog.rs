//! Model identifiers and capabilities advertised by the AutoClaw desktop catalog.
use std::sync::{Arc, LazyLock, RwLock};

#[cfg(any(test, feature = "upstream-hyper"))]
use serde::Deserialize;

use super::zai_builtin_models;
#[cfg(feature = "upstream-hyper")]
use crate::adapters::{CancellationToken, TimeoutProfile, UpstreamRequest};
use crate::adapters::{
    CoreError, DiscoveredModel, Result, TargetFormat, UpstreamClient,
    discovery::build_discovered_model_full,
};

#[cfg(feature = "upstream-hyper")]
const CATALOG_URL: &str =
    "https://autoglm-api.autoglm.ai/autoclaw-proxy/proxy/autoclaw-model-config";
#[cfg(feature = "upstream-hyper")]
const MAX_CATALOG_BYTES: usize = 512 * 1024;

#[derive(Clone)]
pub(crate) struct ManagedModel {
    pub upstream_id: String,
    pub model: DiscoveredModel,
    discovered_at: u64,
}

static CATALOG: RwLock<Option<Arc<[ManagedModel]>>> = RwLock::new(None);

// The two established aliases are safe before the first successful remote read.
// Never infer a request ID from a prefix or the requested model's display name.
const BOOTSTRAP: [(&str, &str); 2] = [
    ("GLM-5.3", "zaicoding_glm-5.3"),
    ("GLM-5.3-Flash", "zai_glm-5.3-flash"),
];

fn managed_models() -> Arc<[ManagedModel]> {
    static FALLBACK: LazyLock<Arc<[ManagedModel]>> = LazyLock::new(|| {
        BOOTSTRAP
            .iter()
            .map(|&(name, id)| ManagedModel {
                upstream_id: id.into(),
                model: build_discovered_model_full(
                    name.into(),
                    None,
                    TargetFormat::Openai,
                    None,
                    None,
                ),
                discovered_at: 0,
            })
            .collect()
    });
    CATALOG
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .as_ref()
        .map_or_else(|| Arc::clone(&FALLBACK), Arc::clone)
}

/// A wallet read older than a catalog expansion cannot deny a newly listed model.
pub fn autoclaw_catalog_newer_than_wallet(model: &str, fetched_at: &str) -> bool {
    let Ok(fetched_at) = fetched_at.parse::<u64>() else {
        return false;
    };
    managed_models().iter().any(|entry| {
        entry.discovered_at > fetched_at
            && entry.model.model_id.as_str().eq_ignore_ascii_case(model)
    })
}

pub fn autoclaw_managed_model_ids() -> Vec<String> {
    managed_models()
        .iter()
        .map(|m| m.model.model_id.to_string())
        .collect()
}

pub(crate) fn find_managed_model(model: &str) -> Option<ManagedModel> {
    managed_models()
        .iter()
        .find(|entry| entry.model.model_id.as_str().eq_ignore_ascii_case(model))
        .cloned()
}

#[cfg(any(test, feature = "upstream-hyper"))]
#[derive(Deserialize)]
struct Catalog {
    models: Vec<Entry>,
}

#[cfg(any(test, feature = "upstream-hyper"))]
#[derive(Deserialize)]
#[serde(untagged)]
enum Entry {
    Id(String),
    Model(EntryFields),
}

#[cfg(any(test, feature = "upstream-hyper"))]
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct EntryFields {
    id: String,
    name: Option<String>,
    api: Option<String>,
    reasoning: Option<bool>,
    input: Option<Vec<String>>,
    context_window: Option<i64>,
    max_tokens: Option<i64>,
}

#[cfg(any(test, feature = "upstream-hyper"))]
fn invalid_catalog() -> CoreError {
    CoreError::Parse("Invalid AutoClaw model catalog".into())
}

#[cfg(any(test, feature = "upstream-hyper"))]
fn parse_catalog(body: &[u8]) -> Result<Vec<ManagedModel>> {
    let catalog: Catalog = serde_json::from_slice(body).map_err(|_| invalid_catalog())?;
    if catalog.models.is_empty() || catalog.models.len() > 128 {
        return Err(invalid_catalog());
    }
    let mut models: Vec<ManagedModel> = Vec::with_capacity(catalog.models.len());
    for entry in catalog.models {
        let (id, name, format, reasoning, input, context, output) = match entry {
            Entry::Id(id) => (id, None, TargetFormat::Openai, None, None, None, None),
            Entry::Model(m) => {
                let format = match m.api.as_deref() {
                    None | Some("openai-completions") => TargetFormat::Openai,
                    Some("anthropic-messages") => TargetFormat::Anthropic,
                    Some(_) => return Err(invalid_catalog()),
                };
                let context = m
                    .context_window
                    .filter(|v| (1_000..=10_000_000).contains(v));
                let output = m
                    .max_tokens
                    .filter(|v| (1..=1_000_000).contains(v) && context.is_none_or(|c| *v < c));
                (m.id, m.name, format, m.reasoning, m.input, context, output)
            }
        };
        if !valid_model_id(&id) {
            return Err(invalid_catalog());
        }
        if models.iter().any(|m| m.upstream_id == id) {
            continue;
        }
        let name = name.filter(|n| !n.trim().is_empty() && n.len() <= 256);
        // Preserve existing public IDs. New models use a token-safe official
        // display name (e.g. GLM-5.4); other names use the upstream ID itself.
        let public_id = BOOTSTRAP
            .iter()
            .find_map(|&(public, wire)| (id == wire).then_some(public))
            .or_else(|| {
                name.as_deref().filter(|n| {
                    valid_model_id(n)
                        && !BOOTSTRAP
                            .iter()
                            .any(|(alias, _)| alias.eq_ignore_ascii_case(n))
                })
            })
            .unwrap_or(&id);
        if models
            .iter()
            .any(|m| m.model.model_id.as_str().eq_ignore_ascii_case(public_id))
        {
            return Err(invalid_catalog());
        }
        let mut model = build_discovered_model_full(
            public_id.to_owned(),
            name.clone(),
            format,
            context,
            output,
        );
        if let Some(input) = input {
            let vision = input.iter().any(|i| i == "image");
            model.input_modalities = Some(
                input
                    .into_iter()
                    .filter(|i| matches!(i.as_str(), "text" | "image"))
                    .collect(),
            );
            if let Some(caps) = model.capabilities.as_mut() {
                caps.vision = Some(vision);
            }
        }
        if let Some(caps) = model.capabilities.as_mut() {
            caps.reasoning = reasoning.or(caps.reasoning);
        }
        models.push(ManagedModel {
            upstream_id: id,
            model,
            discovered_at: 0,
        });
    }
    Ok(models)
}

#[cfg(any(test, feature = "upstream-hyper"))]
fn valid_model_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

#[cfg(feature = "upstream-hyper")]
async fn load_catalog(upstream: &Arc<UpstreamClient>, token: &str) -> Result<Vec<ManagedModel>> {
    let mut req = UpstreamRequest::get_json(CATALOG_URL);
    super::autoclaw_wire::set_catalog_headers(&mut req, token)?;
    let mut response = upstream
        .call(req, TimeoutProfile::Quota, CancellationToken::new())
        .await
        .map_err(|_| {
            CoreError::UpstreamConnection("AutoClaw model catalog request failed".into())
        })?;
    if response.status.as_u16() == 401 {
        return Err(CoreError::Auth(
            "AutoClaw catalog credential rejected".into(),
        ));
    }
    if !response.status.is_success() {
        return Err(CoreError::UpstreamConnection(format!(
            "AutoClaw model catalog returned HTTP {}",
            response.status.as_u16()
        )));
    }
    let mut body = bytes::BytesMut::new();
    while let Some(chunk) = response
        .body
        .next_chunk()
        .await
        .map_err(|_| invalid_catalog())?
    {
        if chunk.len() > MAX_CATALOG_BYTES - body.len() {
            return Err(invalid_catalog());
        }
        body.extend_from_slice(&chunk);
    }
    parse_catalog(&body)
}

#[cfg(not(feature = "upstream-hyper"))]
async fn load_catalog(_: &Arc<UpstreamClient>, _: &str) -> Result<Vec<ManagedModel>> {
    Err(CoreError::UpstreamConnection(
        "AutoClaw catalog transport unavailable".into(),
    ))
}

pub(crate) async fn discover(
    upstream: &Arc<UpstreamClient>,
    token: &str,
) -> Result<Vec<DiscoveredModel>> {
    if !token.is_empty() {
        let mut models = load_catalog(upstream, token).await?;
        let mut catalog = CATALOG
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        stamp_discovery(
            &mut models,
            catalog.as_deref(),
            openproxy_types::now_unix_secs_str()
                .parse()
                .unwrap_or_default(),
        );
        *catalog = Some(models.into());
    }
    let mut models = zai_builtin_models();
    for entry in managed_models().iter() {
        if let Some(existing) = models
            .iter_mut()
            .find(|m| m.model_id == entry.model.model_id)
        {
            let mut discovered = entry.model.clone();
            discovered.context_length = discovered.context_length.or(existing.context_length);
            discovered.max_output_tokens =
                discovered.max_output_tokens.or(existing.max_output_tokens);
            *existing = discovered;
        } else {
            models.push(entry.model.clone());
        }
    }
    Ok(models)
}

fn stamp_discovery(models: &mut [ManagedModel], previous: Option<&[ManagedModel]>, now: u64) {
    for model in models {
        model.discovered_at = previous
            .unwrap_or_default()
            .iter()
            .find(|old| {
                old.model.model_id == model.model.model_id && old.upstream_id == model.upstream_id
            })
            .map_or_else(
                || {
                    if previous.is_none()
                        && BOOTSTRAP.iter().any(|&(name, id)| {
                            model.model.model_id.as_str() == name && model.upstream_id == id
                        })
                    {
                        0
                    } else {
                        now
                    }
                },
                |old| old.discovered_at,
            );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "upstream-hyper")]
    #[tokio::test]
    async fn autoclaw_catalog_refresh_updates_cache_and_keeps_last_good_on_http_error() {
        use crate::upstream::tests_helper::build_mock_upstream_routing;
        let upstream = build_mock_upstream_routing(|path| {
            assert_eq!(path, "/autoclaw-proxy/proxy/autoclaw-model-config");
            (200, r#"{"models":["zaicoding_glm-5.3","zai_glm-5.3-flash",{"id":"zai_glm-x-preview","name":"GLM-5.4"},{"id":"zai_test_dynamic","name":"GLM-Test-Dynamic","api":"anthropic-messages"}]}"#.into())
        }).await;
        let original = CATALOG.read().unwrap().clone();
        let models = discover(&upstream, "fixture-token").await.unwrap();
        let selected = find_managed_model("glm-test-dynamic").unwrap();
        let new_preview = find_managed_model("glm-5.4").unwrap();
        let unavailable =
            crate::upstream::tests_helper::build_mock_upstream_returning_status(401, "{}").await;
        let failed_refresh = discover(&unavailable, "fixture-token").await;
        let retained = find_managed_model("GLM-Test-Dynamic");
        *CATALOG.write().unwrap() = original;
        assert!(
            models
                .iter()
                .any(|m| m.model_id.as_str() == "GLM-Test-Dynamic")
        );
        assert_eq!(selected.upstream_id, "zai_test_dynamic");
        assert_eq!(selected.model.target_format, TargetFormat::Anthropic);
        assert_eq!(new_preview.upstream_id, "zai_glm-x-preview");
        assert_eq!(new_preview.model.target_format, TargetFormat::Openai);
        assert!(failed_refresh.is_err());
        assert!(retained.is_some());
    }

    #[test]
    fn autoclaw_catalog_keeps_exact_wire_ids_and_new_variants() {
        let models = parse_catalog(
            br#"{"models":[
            {"id":"zaicoding_glm-5.3","name":"GLM-5.3"},
            {"id":"zai_glm-5.3-flash","name":"GLM-5.3-Flash"},
            {"id":"zai_glm-5.3-flashx-legal","name":"GLM-5.3-FlashX-Legal"},
            {"id":"zai_glm-x-preview","name":"GLM-5.4","contextWindow":1048576,
             "maxTokens":307200,"reasoning":true,"input":["image","text"]},
            {"id":"zai_new","name":"Next model","api":"anthropic-messages"}
        ]}"#,
        )
        .unwrap();
        let pairs: Vec<_> = models
            .iter()
            .map(|m| (m.model.model_id.as_str(), m.upstream_id.as_str()))
            .collect();
        assert_eq!(
            pairs,
            [
                ("GLM-5.3", "zaicoding_glm-5.3"),
                ("GLM-5.3-Flash", "zai_glm-5.3-flash"),
                ("GLM-5.3-FlashX-Legal", "zai_glm-5.3-flashx-legal"),
                ("GLM-5.4", "zai_glm-x-preview"),
                ("zai_new", "zai_new")
            ]
        );
        assert_eq!(models[3].model.max_output_tokens, Some(307200));
        assert_eq!(
            models[3].model.capabilities.as_ref().unwrap().vision,
            Some(true)
        );
        assert_eq!(models[4].model.target_format, TargetFormat::Anthropic);
    }

    #[test]
    fn autoclaw_catalog_rejects_empty_malformed_or_ambiguous_updates() {
        for body in [
            r#"{"models":[]}"#,
            r#"{"data":[]}"#,
            r#"{"models":[{"id":"x","api":"other"}]}"#,
            r#"{"models":[{"id":"x","name":"GLM-5.4"},{"id":"y","name":"glm-5.4"}]}"#,
        ] {
            assert!(parse_catalog(body.as_bytes()).is_err());
        }
    }

    #[test]
    fn autoclaw_catalog_only_invalidates_wallet_snapshots_for_new_models() {
        let mut first = parse_catalog(br#"{"models":["zaicoding_glm-5.3", "first"]}"#).unwrap();
        stamp_discovery(&mut first, None, 100);
        let mut next =
            parse_catalog(br#"{"models":["zaicoding_glm-5.3", "first", "second"]}"#).unwrap();
        stamp_discovery(&mut next, Some(&first), 200);
        assert_eq!(
            next.iter().map(|m| m.discovered_at).collect::<Vec<_>>(),
            [0, 100, 200]
        );
    }
}
