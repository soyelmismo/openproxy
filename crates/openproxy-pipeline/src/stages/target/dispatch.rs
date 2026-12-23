//! `DispatchStage` and `CustomAdapterStage`: the terminal stages that send
//! the request upstream (including the antigravity lazy project fetch) and
//! delegate to custom adapter overrides.

use crate::context::PipelineContext;
use crate::stage::{PipelineNext, PipelineStage};
use crate::{FailureContext, PipelineResult};
use openproxy_types::error::CoreError;

use super::formatting::stream_request_url;

#[derive(Clone, Copy)]
pub struct DispatchStage;

impl PipelineStage for DispatchStage {
    async fn execute(
        &self,
        ctx: &mut PipelineContext,
        _next: PipelineNext<'_>,
    ) -> Result<PipelineResult, CoreError> {
        let zdr = ctx.req.zdr;
        // Take `ctx.body_bytes` into an RAII ZDR guard immediately so every early
        // return or `.await` cancellation below wipes the payload under ZDR.
        let body_bytes_guard = ctx
            .body_bytes
            .take()
            .map(|b| crate::zdr_guard::ZdrBytesGuard::new(b, zdr));
        let current = ctx.current_target.as_mut().ok_or_else(|| {
            CoreError::Internal("missing current_target in pipeline context".into())
        })?;
        let cloned_target = current.target.clone();
        let target = &cloned_target;
        let cloned_model = current.model.clone();
        let model = &cloned_model;
        let attempt = ctx.current_target_attempt;
        let race_size = ctx.race_size;
        let started = ctx.started.unwrap_or_else(std::time::Instant::now);
        let trace_id = ctx.trace_id.clone();
        let combo = ctx
            .combo
            .as_ref()
            .ok_or_else(|| CoreError::Internal("missing combo in pipeline context".into()))?;

        let Some(adapter) = crate::context::pinned_adapter(
            &ctx.req,
            &ctx.pipeline.config.adapters,
            &target.provider_id,
        ) else {
            let err = CoreError::ProviderNotFound(target.provider_id.to_string());
            return fail_stage!(ctx, target, &err, Some(model));
        };

        if ctx.race_cancel.as_ref().is_some_and(|c| c.is_cancelled()) {
            return fail_stage!(
                with_trace;
                ctx,
                target,
                &CoreError::RaceLost,
                Some(model),
                CoreError::RaceLost.http_status()
            );
        }

        try_lazy_fetch_antigravity_project(&ctx.pipeline, current).await;

        let api_key = current
            .custom_meta
            .as_deref()
            .map_or(current.api_key.as_str(), |m| m.access_token.as_str());
        let account_label_str = current.api_key_label.as_deref().unwrap_or("");

        let target_format = ctx.target_format.ok_or_else(|| {
            CoreError::Internal("missing target_format in pipeline context".into())
        })?;
        let mut zai_route = ctx.zai_route.take();
        if target.provider_id.as_str() == "zai" && zai_route.is_none() {
            let err = CoreError::Internal("missing prepared Z.ai route".into());
            return fail_stage!(ctx, target, &err, Some(model));
        }
        let body_bytes = body_bytes_guard
            .ok_or_else(|| CoreError::Internal("missing body_bytes in pipeline context".into()))?;
        let resolved_timeouts = ctx.resolved_timeouts.ok_or_else(|| {
            CoreError::Internal("missing resolved_timeouts in pipeline context".into())
        })?;
        let is_streaming = ctx.is_streaming.unwrap_or(false);
        let raw_url = zai_route.as_ref().map_or_else(
            || {
                adapter.build_chat_url_for_account(
                    target_format,
                    &model.model_id,
                    account_label_str,
                )
            },
            |prepared| prepared.route.url.clone(),
        );
        let raw_url = openproxy_adapters::apply_client_profile_url(
            raw_url,
            target_format,
            current.client_profile(),
        );
        let effective_key = zai_route
            .as_ref()
            .map_or(api_key, |prepared| prepared.route.credential.as_str());

        let mut result = match finalize_and_dispatch(TargetDispatchArgs {
            pipeline: &ctx.pipeline,
            req: &ctx.req,
            combo,
            current,
            adapter: &adapter,
            target_format,
            raw_url,
            effective_key,
            zai_route: zai_route.as_ref(),
            body_bytes: body_bytes.clone_bytes(),
            resolved_timeouts: &resolved_timeouts,
            idle_ceiling_ms: ctx.idle_ceiling_ms,
            started,
            attempt,
            race_size,
            trace_id,
            is_streaming,
            emit_connecting: true,
        })
        .await
        {
            Ok(res) => res,
            Err(error) => {
                drop(body_bytes);
                return fail_stage!(ctx, target, &error, Some(model));
            }
        };

        // Only ZCode and Coding Plan share both the model namespace and the
        // Anthropic request contract. AutoClaw depletion must not replay a
        // managed-model request on a paid product.
        let starter_depleted = zai_route.as_ref().is_some_and(|prepared| {
            prepared.route.source == openproxy_types::quota::QuotaSource::ZcodeStarter
        }) && result
            .error
            .as_ref()
            .is_some_and(openproxy_adapters::adapters::zai::is_zcode_entitlement_exhaustion);
        if starter_depleted
            // A streaming request can still be retried while nothing has been
            // written to the client: the Depleted signal is raised by
            // `dispatch_upstream` itself, before any byte reaches the sink.
            // Gating on `is_streaming` alone therefore discards the paid quota
            // on every streaming request and turns a recoverable exhaustion
            // into a hard 403 for the caller.
            && !ctx.req.has_stream_output()
            && let Some(prepared) = zai_route.as_mut()
            && crate::stages::zai::prepare_zai_paid_fallback(
                &ctx.pipeline,
                prepared,
                model.model_id.as_str(),
                &adapter.config().base_url,
            )
            .await
            .is_ok()
            && !ctx
                .race_cancel
                .as_ref()
                .is_some_and(|cancel| cancel.is_cancelled())
        {
            result = match finalize_and_dispatch(TargetDispatchArgs {
                pipeline: &ctx.pipeline,
                req: &ctx.req,
                combo,
                current,
                adapter: &adapter,
                target_format,
                raw_url: prepared.route.url.clone(),
                effective_key: prepared.route.credential.as_str(),
                zai_route: Some(prepared),
                body_bytes: body_bytes.take(),
                resolved_timeouts: &resolved_timeouts,
                idle_ceiling_ms: ctx.idle_ceiling_ms,
                started,
                attempt,
                race_size,
                trace_id: ctx.trace_id.clone(),
                is_streaming,
                emit_connecting: false,
            })
            .await
            {
                Ok(res) => res,
                Err(error) => return fail_stage!(ctx, target, &error, Some(model)),
            };
        } else {
            drop(body_bytes);
        }

        if let Some(prepared) = zai_route.as_mut()
            && let Some(error) = result.error.as_ref()
            && let Err(error) = crate::stages::zai::record_zai_route_failure(
                &ctx.pipeline,
                prepared,
                model.model_id.as_str(),
                error,
            )
            .await
        {
            return fail_stage!(ctx, target, &error, Some(model), error.http_status());
        }
        update_circuit_breaker_on_result(&ctx.pipeline, target, model, &result);
        update_predictive_limiter_on_result(&ctx.pipeline, target, &result);
        update_account_rate_limited_until_on_result(&ctx.pipeline, target, &result);

        // If Z.ai starter/entitlement exhaustion survived `client_result_error`
        // for fallback inspection and was not recovered, enforce per-provider
        // `sanitize_errors` before leaving DispatchStage so raw upstream
        // payloads never leak when combo-level masking is off or direct-routed.
        if zai_route.is_some()
            && let Some(ref error) = result.error
            && openproxy_adapters::adapters::zai::is_zcode_entitlement_exhaustion(error)
        {
            result.error = Some(
                crate::usage_tracker::mask_provider_error_if_enabled(
                    std::sync::Arc::clone(&ctx.pipeline.conn),
                    combo.id,
                    &target.provider_id,
                    error,
                    ctx.req.zdr,
                )
                .await,
            );
        }

        Ok(result)
    }
}

struct TargetDispatchArgs<'a> {
    pipeline: &'a crate::Pipeline,
    req: &'a crate::PipelineRequest,
    combo: &'a openproxy_types::combos::Combo,
    current: &'a crate::context::ResolvedTarget,
    adapter: &'a openproxy_adapters::adapters::ProviderAdapterEnum,
    target_format: openproxy_types::TargetFormat,
    raw_url: String,
    effective_key: &'a str,
    zai_route: Option<&'a crate::stages::zai::ZaiPreparedRoute>,
    body_bytes: bytes::Bytes,
    resolved_timeouts: &'a crate::timeouts::Timeouts,
    idle_ceiling_ms: Option<u64>,
    started: std::time::Instant,
    attempt: u8,
    race_size: u8,
    trace_id: String,
    is_streaming: bool,
    emit_connecting: bool,
}

async fn finalize_and_dispatch(args: TargetDispatchArgs<'_>) -> Result<PipelineResult, CoreError> {
    let zdr = args.req.zdr;
    let body_bytes = crate::zdr_guard::ZdrBytesGuard::new(args.body_bytes, zdr);
    let target = &args.current.target;
    let model = &args.current.model;
    let url = stream_request_url(args.raw_url, args.is_streaming);
    let mut headers = crate::zdr_guard::ZdrHeadersGuard::new(
        args.adapter
            .build_headers(args.effective_key, args.target_format, &model.model_id),
        zdr,
    );
    let codex_ws = args
        .current
        .custom_meta
        .as_deref()
        .and_then(|m| m.codex_workspace_id.as_deref());
    crate::stages::target_headers::propagate_provider_target_headers_with_profile(
        &mut headers,
        target.provider_id.as_str(),
        args.adapter.id().as_str(),
        &args.req.request_headers,
        &args.req.openai_request,
        codex_ws,
        args.current.client_profile(),
    );

    if args.emit_connecting {
        openproxy_types::emit_stage_event!(
            request_id: args.req.request_id,
            trace_id: args.trace_id.clone(),
            stage: "connecting",
            elapsed_ms: args.started.elapsed().as_millis() as u64,
            session_hash: if zdr {
                None
            } else {
                crate::session_affinity::SessionAffinityRegistry::extract_session_hash(args.req)
            },
            api_key_id: args.req.api_key_id,
        );
    }

    // Finalize only after formatting, wrapping, parameter stripping and
    // header propagation. Signatures and body-derived headers must describe
    // the exact bytes sent to the upstream, independently of the schema.
    let body_bytes = crate::zdr_guard::ZdrBytesGuard::new(
        args.adapter
            .finalize_request(
                body_bytes.take(),
                &mut headers,
                args.target_format,
                &model.model_id,
                args.current,
            )
            .and_then(|body| {
                let body = crate::zdr_guard::ZdrBytesGuard::new(body, zdr);
                if let Some(prepared) = args.zai_route {
                    prepared.route.finalize(body.take(), &mut headers)
                } else {
                    Ok(body.take())
                }
            })?,
        zdr,
    );

    // If an explicit client profile is active (and provider isn't already the native one),
    // apply the client profile's finalization rules (e.g. CCH signature, billing headers).
    let body_bytes = if let Some(profile) = args.current.client_profile()
        && args.adapter.id().as_str() != "claude-code"
    {
        crate::zdr_guard::ZdrBytesGuard::new(
            crate::stages::profile_cloaking::finalize_profile_request(
                body_bytes.take(),
                &mut headers,
                profile,
                args.target_format,
                args.current,
            )?,
            zdr,
        )
    } else {
        body_bytes
    };

    let thread_key = crate::message_threads::route_key(args.req, target, model, args.target_format);
    if let Some(key) = thread_key
        && args
            .pipeline
            .message_threads
            .should_opt_in_synthetic_threads(&key)
    {
        use openproxy_adapters::adapters::claude_code::{
            cloaking::BETA_MESSAGE_THREADS, merge_claude_beta_header,
        };
        merge_claude_beta_header(&mut headers, BETA_MESSAGE_THREADS);
    }
    // The adapter/custom profile may append signatures, billing headers or
    // provider envelopes after `FormattingStage` measured the body. Re-run
    // the budget on the exact bytes about to be dispatched so a finalizer
    // cannot grow the payload past the admitted maximum.
    crate::credit_budget::check_prepaid_dispatch(
        args.pipeline,
        args.req,
        args.combo,
        target,
        model,
        body_bytes.len(),
    )
    .await?;

    let result = Box::pin(args.pipeline.dispatcher.dispatch_upstream(
        crate::dispatcher::DispatchParams {
            target,
            combo: args.combo,
            req: args.req.clone(),
            model,
            target_format: args.target_format,
            url: &url,
            headers: &headers,
            body_bytes: body_bytes.take(),
            resolved_timeouts: args.resolved_timeouts,
            idle_ceiling_ms: args.idle_ceiling_ms,
            started: args.started,
            attempt: args.attempt,
            race_size: args.race_size,
            trace_id: args.trace_id,
            is_streaming: args.is_streaming,
            allow_loopback: args.adapter.config().allow_loopback,
        },
    ))
    .await;
    if let Some(key) = thread_key
        && let Some(CoreError::UpstreamError { status, body, .. }) = result.error.as_ref()
    {
        if body.contains("thread_unsupported") {
            args.pipeline.message_threads.mark_stateless(&key);
        } else if *status == 404
            || [
                "thread_not_found",
                "thread_fingerprint_mismatch",
                "thread_already_continued",
                "previous_message_id_invalid",
            ]
            .iter()
            .any(|s| body.contains(s))
        {
            args.pipeline.message_threads.invalidate(&key);
        }
    }
    Ok(result)
}

async fn try_lazy_fetch_antigravity_project(
    pipeline: &crate::Pipeline,
    current: &mut crate::context::ResolvedTarget,
) {
    if current.target.provider_id.as_str() != "antigravity" {
        return;
    }
    let Some(custom_meta) = current.custom_meta.as_deref_mut() else {
        return;
    };
    if custom_meta.antigravity_project.is_some() {
        return;
    }
    let Some(ref meta_str) = custom_meta.antigravity_metadata else {
        return;
    };
    let Ok(metadata) = serde_json::from_str::<serde_json::Value>(meta_str) else {
        return;
    };

    tracing::info!(
        "Lazy fetching antigravity projectId for target {}",
        current.target.id.0
    );
    match openproxy_adapters::adapters::antigravity::load_code_assist(
        &pipeline.config.upstream_client,
        &custom_meta.access_token,
        &metadata,
    )
    .await
    {
        Ok(Some(pid)) => {
            tracing::info!("Successfully fetched antigravity projectId: {}", pid);
            custom_meta.antigravity_project = Some(pid.clone());
            if let Some(account_id) = current.target.account_id {
                let mk = std::sync::Arc::clone(&pipeline.config.master_key);
                let result = pipeline
                    .async_repo()
                    .run(move |repo| {
                        repo.update_antigravity_project_id(mk.as_ref(), account_id.0, &pid)
                    })
                    .await;
                if let Err(e) = result {
                    tracing::error!("Failed to update antigravity project id in db: {}", e);
                }
            }
        }
        Ok(None) => tracing::warn!("loadCodeAssist returned Ok(None)"),
        Err(e) => tracing::error!("loadCodeAssist failed: {}", e),
    }
}

pub(crate) use crate::stages::target_breaker::*;

#[derive(Clone, Copy)]
pub struct CustomAdapterStage;

impl PipelineStage for CustomAdapterStage {
    async fn execute(
        &self,
        ctx: &mut PipelineContext,
        next: PipelineNext<'_>,
    ) -> Result<PipelineResult, CoreError> {
        let Some(current) = ctx.current_target.as_mut() else {
            return Err(CoreError::Internal(
                "missing current_target in pipeline context".into(),
            ));
        };
        let cloned_target = current.target.clone();
        let target = &cloned_target;
        let Some(_adapter) = crate::context::pinned_adapter(
            &ctx.req,
            &ctx.pipeline.config.adapters,
            &target.provider_id,
        ) else {
            let err = CoreError::ProviderNotFound(target.provider_id.to_string());
            return fail_stage!(with_trace; ctx, target, &err, Some(&current.model), 0);
        };

        next.execute(ctx).await
    }
}
