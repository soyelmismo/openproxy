//! System One service: routing resolution, multi-target dispatch, and usage recording.

use std::sync::Arc;
use std::time::Instant;

use openproxy_adapters::ProviderAdapter;
use openproxy_adapters::adapters::ProviderAdapterEnum;
use openproxy_adapters::upstream::{UpstreamClient, UpstreamResponse};
use openproxy_db::DbPool;
use openproxy_db::secrets::MasterKey;
use openproxy_pipeline::circuit_breaker::CircuitBreakerRegistry;
use openproxy_types::{
    CoreError, EndpointKind, Result,
    ids::{ApiKeyId, RequestId, TraceId},
    systemone::{SystemOneRequest, SystemOneResponse},
};

use crate::routing::{self, RoutingPlan};

pub use crate::unary::{
    HostLocal, UnaryCharge, UnaryCreditLease, UnaryTarget as SystemOneTargets, UnaryTarget,
    UnaryUsageArgs, is_target_available, map_upstream_status_error,
    record_unary_target_success_async, record_unary_usage, record_unary_usage_async,
    resolve_api_key, resolve_unary_targets,
};

pub type SystemOneUsageArgs<'a> = UnaryUsageArgs<'a>;

pub fn resolve_system_one_targets(
    db_pool: &DbPool,
    routing_plan: RoutingPlan,
    req_model: &str,
    api_key_id: Option<ApiKeyId>,
    started: Instant,
) -> Result<Vec<SystemOneTargets>> {
    resolve_unary_targets(
        db_pool,
        routing_plan,
        req_model,
        EndpointKind::SystemOne,
        api_key_id,
        started,
    )
}

async fn dispatch_system_one_request(
    upstream_client: &Arc<UpstreamClient>,
    adapter: &ProviderAdapterEnum,
    upstream_url: &str,
    api_key: &str,
    upstream_model_id: &str,
    req: &SystemOneRequest,
) -> Result<(
    UpstreamResponse,
    openproxy_adapters::adapters::SystemOneChoiceIds,
)> {
    let prepared = adapter.prepare_system_one_request(req, upstream_model_id)?;
    let response = crate::unary::call_unary_upstream(
        upstream_client,
        adapter,
        upstream_url,
        api_key,
        upstream_model_id,
        prepared.body,
        false,
    )
    .await?;
    Ok((response, prepared.choice_ids))
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_single_system_one(
    db_pool: &DbPool,
    upstream_client: &Arc<UpstreamClient>,
    circuit_breaker: &CircuitBreakerRegistry,
    master_key: &MasterKey,
    adapter: &ProviderAdapterEnum,
    target: &UnaryTarget,
    req: &SystemOneRequest,
    local_executor: Option<openproxy_adapters::adapters::LocalSystemOneExecutor>,
    upstream_error_status: &mut Option<u16>,
) -> Result<(SystemOneResponse, u16)> {
    if let Some(execute) = local_executor {
        let mut req_clone = req.clone();
        req_clone.model = Some(target.upstream_model.clone());
        let parsed_response = tokio::task::spawn_blocking(move || execute(&req_clone))
            .await
            .map_err(|e| {
                CoreError::Internal(format!("local SystemOne worker join error: {e}"))
            })??;

        parsed_response.validate_answers(req)?;
        crate::guarded_unary_target!(record_success: circuit_breaker, target);
        return Ok((parsed_response, 200));
    }

    let upstream_url = adapter.build_system_one_url();
    let api_key = crate::unary::resolve_api_key_async(
        db_pool,
        master_key,
        target.account_id,
        &target.provider,
    )
    .await?;

    let (response, choice_ids) = dispatch_system_one_request(
        upstream_client,
        adapter,
        &upstream_url,
        &api_key,
        &target.upstream_model,
        req,
    )
    .await
    .map_err(|e| {
        crate::guarded_unary_target!(record_failure: circuit_breaker, target);
        tracing::warn!(
            "SystemOne target failed (connection error): provider={}, error={:?}",
            target.provider,
            e
        );
        e
    })?;

    let http_status = response.status.as_u16();
    *upstream_error_status = (http_status >= 400).then_some(http_status);
    let (body_bytes, status_code) =
        crate::unary::collect_unary_response(response, circuit_breaker, target, "SystemOne")
            .await?;

    let parsed_response = serde_json::from_slice(&body_bytes)
        .map_err(|e| CoreError::Parse(format!("systemone response: {e}")))
        .and_then(|json| adapter.translate_system_one_response(json))
        .and_then(|mut parsed| {
            choice_ids.restore(&mut parsed)?;
            parsed.validate_answers(req)?;
            Ok(parsed)
        })
        .inspect_err(|e| {
            crate::guarded_unary_target!(record_failure: circuit_breaker, target);
            tracing::warn!(provider = %target.provider, error = %e, "Invalid SystemOne upstream response");
        })
        .map_err(|_| {
            CoreError::upstream_error(
                502,
                target.provider.as_str(),
                &target.upstream_model,
                "Invalid SystemOne upstream response",
                false,
            )
        })?;
    crate::guarded_unary_target!(record_success: circuit_breaker, target);

    Ok((parsed_response, status_code))
}

pub async fn execute_system_one(
    deps: crate::unary::UnaryDeps<'_>,
    req: SystemOneRequest,
    api_key_id: Option<ApiKeyId>,
    recording: bool,
    request_id: RequestId,
) -> Result<SystemOneResponse> {
    let crate::unary::UnaryDeps {
        db_pool,
        adapters,
        upstream_client,
        circuit_breaker,
        master_key,
    } = deps;
    let started = Instant::now();

    let mut credit = UnaryCreditLease::admit(db_pool, api_key_id).await?;

    let req_model = req.model.as_deref().unwrap_or("jev-latest");
    let routing_plan = routing::resolve_routing(db_pool, req_model).await?;
    let targets = crate::unary::resolve_unary_targets_async(
        db_pool,
        routing_plan,
        req_model,
        EndpointKind::SystemOne,
        api_key_id,
        started,
    )
    .await?;

    let mut last_error = None;
    let mut attempt = 0_u8;

    for target in targets {
        crate::guarded_unary_target!(check_async: db_pool, circuit_breaker, target);

        let Some(adapter) = adapters.iter().find(|a| a.id() == &target.provider) else {
            tracing::warn!("No adapter found for provider {}", target.provider);
            continue;
        };

        let local_executor = adapter.local_system_one_executor();
        let bound = match credit
            .authorize_dispatch(
                db_pool,
                &target,
                UnaryCharge::SystemOne(&req),
                HostLocal::confirm(&target, local_executor.is_some()),
            )
            .await
        {
            Ok(bound) => bound,
            Err(error) => {
                last_error = Some(error);
                continue;
            }
        };

        attempt = attempt.saturating_add(1);
        let trace_id = TraceId::new();
        let attempt_started = Instant::now();
        let emit = |stage: &str, status_code: Option<u16>, error: Option<&str>| {
            openproxy_types::emit_stage_event!(
                request_id: request_id,
                trace_id: trace_id,
                stage: stage,
                elapsed_ms: attempt_started.elapsed().as_millis() as u64,
                provider_id: &target.provider,
                upstream_model_id: target.upstream_model.as_str(),
                status_code: status_code,
                error: error,
                endpoint_kind: EndpointKind::SystemOne,
                api_key_id: api_key_id,
            );
        };
        let usage_args = |status_code, client_response| {
            let mut args = crate::unary::UnaryUsageArgs::from_target(
                &target,
                EndpointKind::SystemOne,
                status_code,
                attempt_started.elapsed().as_millis() as u64,
            )
            .with_request_id(request_id)
            .with_api_key_id(api_key_id);
            args.attempt_meta = Some(crate::unary::UnaryAttemptMeta {
                trace_id,
                attempt,
                client_response,
            });
            args
        };
        emit("attempt_started", None, None);
        let mut upstream_error_status = None;
        match dispatch_single_system_one(
            db_pool,
            upstream_client,
            circuit_breaker,
            master_key,
            adapter,
            &target,
            &req,
            local_executor,
            &mut upstream_error_status,
        )
        .await
        {
            Ok((parsed_response, status_code)) => {
                let (input_tokens, output_tokens) =
                    parsed_response.usage.as_ref().map_or((None, None), |u| {
                        (Some(u.input_tokens as u32), Some(u.output_tokens as u32))
                    });

                let (request_body, response_body) =
                    crate::unary::serialize_recorded_bodies(recording, &req, &parsed_response);

                let mut args = usage_args(status_code, true).with_json(request_body, response_body);
                if input_tokens.is_some() || output_tokens.is_some() {
                    args = args.with_tokens(input_tokens, output_tokens);
                }
                if let Err(error) = credit.settle_quoted(db_pool, &args, bound.as_ref()).await {
                    emit("failed", Some(error.http_status()), Some(error.code()));
                    return Err(error);
                }
                emit("completed", Some(status_code), None);

                tracing::info!("SystemOne request succeeded after {attempt} attempts");
                return Ok(parsed_response);
            }
            Err(e) => {
                let status = upstream_error_status.unwrap_or_else(|| e.http_status());
                // Keep provider response bodies and supplied criteria out of the event/usage feed.
                let label = e.code();
                emit("failed", Some(status), Some(label));
                let mut args = usage_args(status, false);
                args.error_msg = Some(label.to_owned());
                if let Err(error) = record_unary_usage_async(db_pool, &args).await {
                    // Observability failures must not prevent fallback to an eligible target.
                    tracing::error!(%request_id, %trace_id, %error, "Failed to persist SystemOne attempt");
                }
                last_error = Some(e);
            }
        }
    }

    Err(last_error
        .unwrap_or_else(|| CoreError::Internal("No valid SystemOne targets found".into())))
}
