//! Embedding service: routing resolution, multi-target dispatch, and usage recording.

use std::sync::Arc;
use std::time::Instant;

use openproxy_adapters::adapters::ProviderAdapterEnum;
use openproxy_adapters::upstream::{UpstreamClient, UpstreamResponse};
use openproxy_db::DbPool;
use openproxy_db::secrets::MasterKey;
use openproxy_pipeline::circuit_breaker::CircuitBreakerRegistry;
use openproxy_types::{
    EmbeddingRequest, EmbeddingResponse, EndpointKind, Result, ResultExt, ids::ApiKeyId,
};

use crate::routing::RoutingPlan;

pub use crate::unary::{
    HostLocal, UnaryCharge, UnaryCreditLease, UnaryDeps, UnaryTarget as EmbeddingTargets,
    UnaryTarget, UnaryUsageArgs, is_target_available, map_upstream_status_error,
    record_unary_target_success_async, record_unary_usage, record_unary_usage_async,
    resolve_api_key, resolve_unary_targets,
};

pub type EmbeddingUsageArgs<'a> = UnaryUsageArgs<'a>;

/// Whether this target is answered by the host-local embedding engine rather
/// than an HTTP upstream.
///
/// The budget gate uses it to know that no metered upstream is spent (so a
/// missing price is not a free ride). It must stay the *same* predicate as the
/// short-circuit in [`dispatch_single_embedding`].
#[cfg(feature = "embed-engine")]
fn is_native_embedding_target(target: &UnaryTarget) -> bool {
    target.provider.as_str() == "embeddinggemma" && openproxy_adapters::embed_engine::is_enabled()
}

#[cfg(not(feature = "embed-engine"))]
fn is_native_embedding_target(_target: &UnaryTarget) -> bool {
    false
}

pub fn resolve_embedding_targets(
    db_pool: &DbPool,
    routing_plan: RoutingPlan,
    req_model: &str,
    api_key_id: Option<ApiKeyId>,
    started: Instant,
) -> Result<Vec<EmbeddingTargets>> {
    resolve_unary_targets(
        db_pool,
        routing_plan,
        req_model,
        EndpointKind::Embedding,
        api_key_id,
        started,
    )
}

fn encode_floats_base64(floats: &[f32]) -> String {
    use base64::Engine as _;
    let mut bytes = Vec::with_capacity(floats.len() * 4);
    for &f in floats {
        bytes.extend_from_slice(&f.to_le_bytes());
    }
    base64::engine::general_purpose::STANDARD.encode(&bytes)
}

fn decode_base64_floats(encoded: &str) -> Option<Box<[f32]>> {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .ok()?;
    if bytes.len() % 4 != 0 {
        return None;
    }
    let floats: Vec<f32> = bytes
        .chunks_exact(4)
        .map(|chunk| f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
        .collect();
    Some(floats.into_boxed_slice())
}

fn finalize_embedding_response(
    mut response: EmbeddingResponse,
    req: &EmbeddingRequest,
) -> EmbeddingResponse {
    if response.model.is_empty() {
        response.model = req.model.clone();
    }
    match req.encoding_format.as_deref() {
        Some("base64") => {
            let converted: Vec<openproxy_types::embeddings::EmbeddingObject> = response
                .data
                .into_vec()
                .into_iter()
                .map(|mut obj| {
                    if let openproxy_types::embeddings::EmbeddingVector::Floats(ref floats) =
                        obj.embedding
                    {
                        obj.embedding = openproxy_types::embeddings::EmbeddingVector::Base64(
                            encode_floats_base64(floats),
                        );
                    }
                    obj
                })
                .collect();
            response.data = converted.into_boxed_slice();
        }
        None | Some("float") => {
            let converted: Vec<openproxy_types::embeddings::EmbeddingObject> = response
                .data
                .into_vec()
                .into_iter()
                .map(|mut obj| {
                    if let openproxy_types::embeddings::EmbeddingVector::Base64(ref encoded) =
                        obj.embedding
                        && let Some(floats) = decode_base64_floats(encoded)
                    {
                        obj.embedding =
                            openproxy_types::embeddings::EmbeddingVector::Floats(floats);
                    }
                    obj
                })
                .collect();
            response.data = converted.into_boxed_slice();
        }
        Some(_) => {}
    }
    response
}

pub async fn dispatch_embedding_request(
    upstream_client: &Arc<UpstreamClient>,
    adapter: &ProviderAdapterEnum,
    upstream_url: &str,
    api_key: &str,
    upstream_model_id: &str,
    target_format: openproxy_types::TargetFormat,
    req: &EmbeddingRequest,
) -> Result<UpstreamResponse> {
    let payload = adapter.format_embedding_request(target_format, req, upstream_model_id)?;
    crate::unary::call_unary_upstream(
        upstream_client,
        adapter,
        upstream_url,
        api_key,
        upstream_model_id,
        payload,
        false,
    )
    .await
}

async fn dispatch_single_embedding(
    db_pool: &DbPool,
    upstream_client: &Arc<UpstreamClient>,
    circuit_breaker: &CircuitBreakerRegistry,
    master_key: &MasterKey,
    adapter: &ProviderAdapterEnum,
    target: &UnaryTarget,
    req: &EmbeddingRequest,
) -> Result<(EmbeddingResponse, u16)> {
    // Native engine: same semantics as the laya shortcut in systemone.rs — the
    // provider id is the switch, and no HTTP hop happens at all. Task side is
    // decided by the model alias: `*-doc` (or any alias containing "doc")
    // embeds corpus text, everything else is a query.
    #[cfg(feature = "embed-engine")]
    if is_native_embedding_target(target) {
        let task = if target.upstream_model.contains("doc") {
            openproxy_adapters::embed_engine::EmbedTask::Document
        } else {
            openproxy_adapters::embed_engine::EmbedTask::Query
        };
        let inputs: Vec<openproxy_adapters::embed_engine::EmbedInput> = match &req.input {
            openproxy_types::embeddings::EmbeddingInput::Single(s) => {
                vec![openproxy_adapters::embed_engine::EmbedInput::Text { text: s.clone() }]
            }
            openproxy_types::embeddings::EmbeddingInput::Array(arr) => arr
                .iter()
                .map(|s| openproxy_adapters::embed_engine::EmbedInput::Text { text: s.clone() })
                .collect(),
            _ => {
                return Err(openproxy_types::CoreError::Validation(
                    "native embed engine accepts text input only".into(),
                ));
            }
        };
        let dimensions = req.dimensions.unwrap_or(0) as usize;
        let vectors = openproxy_adapters::embed_engine::execute_embedding(inputs, task, dimensions)
            .await
            .map_err(|e| {
                openproxy_types::CoreError::Internal(format!("embed_engine execution error: {e}"))
            })?;

        crate::guarded_unary_target!(record_success: circuit_breaker, target);
        let data = vectors
            .into_iter()
            .enumerate()
            .map(
                |(index, embedding)| openproxy_types::embeddings::EmbeddingObject {
                    object: "embedding".to_string(),
                    embedding: openproxy_types::embeddings::EmbeddingVector::Floats(
                        embedding.into_boxed_slice(),
                    ),
                    index,
                },
            )
            .collect();
        let resp = finalize_embedding_response(
            EmbeddingResponse {
                object: "list".to_string(),
                data,
                model: req.model.clone(),
                usage: openproxy_types::embeddings::EmbeddingUsage::default(),
            },
            req,
        );
        return Ok((resp, 200));
    }

    // The wire format is derived from the provider, not the request: Gemini
    // speaks Gemini whatever the caller sent. `Mixed` providers fall back to
    // OpenAI, which is the dialect every embeddings endpoint shares.
    let target_format = openproxy_adapters::adapters::resolve_target_format(
        adapter.format(),
        openproxy_types::TargetFormat::Openai,
    );

    let upstream_url = adapter.build_embeddings_url(&openproxy_types::ModelId::new(
        target.upstream_model.clone(),
    ));
    let api_key = crate::unary::resolve_api_key_async(
        db_pool,
        master_key,
        target.account_id,
        &target.provider,
    )
    .await?;

    let response = dispatch_embedding_request(
        upstream_client,
        adapter,
        &upstream_url,
        &api_key,
        &target.upstream_model,
        target_format,
        req,
    )
    .await
    .map_err(|e| {
        crate::guarded_unary_target!(record_failure: circuit_breaker, target);
        tracing::warn!(
            "Embedding target failed (connection error): provider={}, error={:?}",
            target.provider,
            e
        );
        e
    })?;

    let (body_bytes, status_code) =
        crate::unary::collect_unary_response(response, circuit_breaker, target, "Embedding")
            .await?;

    // Embeddings have no streaming variant, so this is the single response
    // hook. The default is the identity, which is correct for every
    // OpenAI-shaped provider; the others override it on the adapter.
    let parsed_response: EmbeddingResponse = adapter
        .translate_embedding_response(
            serde_json::from_slice(&body_bytes)
                .ctx_parse("failed to parse embedding response body")?,
        )
        .ctx_parse("failed to translate embedding response")?;

    let parsed_response = finalize_embedding_response(parsed_response, req);

    crate::guarded_unary_target!(record_success: circuit_breaker, target);

    Ok((parsed_response, status_code))
}

pub async fn execute_embeddings(
    deps: UnaryDeps<'_>,
    req: EmbeddingRequest,
    api_key_id: Option<ApiKeyId>,
    recording: bool,
) -> Result<EmbeddingResponse> {
    let mut runner = crate::unary::UnaryTargetRunner::admit_and_resolve(
        deps,
        crate::unary::UnaryRunConfig {
            model_name: &req.model,
            fallback_model_label: &req.model,
            endpoint_kind: EndpointKind::Embedding,
            api_key_id,
        },
    )
    .await?;

    while let Some(next) = runner
        .next_authorized(
            |_| UnaryCharge::Embeddings(&req),
            |target| HostLocal::confirm(target, is_native_embedding_target(target)),
        )
        .await
    {
        match dispatch_single_embedding(
            deps.db_pool,
            deps.upstream_client,
            deps.circuit_breaker,
            deps.master_key,
            &next.adapter,
            &next.target,
            &req,
        )
        .await
        {
            Ok((parsed_response, status_code)) => {
                let total_ms = runner.started().elapsed().as_millis() as u64;
                let (request_body, response_body) =
                    crate::unary::serialize_recorded_bodies(recording, &req, &parsed_response);
                let mut args = UnaryUsageArgs::from_target(
                    &next.target,
                    EndpointKind::Embedding,
                    status_code,
                    total_ms,
                )
                .with_api_key_id(api_key_id)
                .with_json(request_body, response_body);
                if parsed_response.usage.prompt_tokens > 0 {
                    args = args.with_tokens(Some(parsed_response.usage.prompt_tokens), None);
                }
                runner
                    .credit
                    .settle_quoted(deps.db_pool, &args, next.bound.as_ref())
                    .await?;
                tracing::info!(
                    "Embedding request succeeded after {} attempts",
                    next.attempt
                );
                return Ok(parsed_response);
            }
            Err(e) => runner.record_error(e),
        }
    }
    Err(runner.into_error())
}

#[cfg(test)]
#[path = "../tests/unit/embeddings.rs"]
mod tests;
