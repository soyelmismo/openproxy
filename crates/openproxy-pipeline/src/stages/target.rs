use crate::context::PipelineContext;
use crate::stage::{PipelineNext, PipelineStage};
use crate::timeouts;
use crate::timeouts::ModelTimeoutOverrides;
use crate::{FailureContext, PipelineResult};
use openproxy_types::error::CoreError;

macro_rules! fail_stage {
    ($ctx:expr, $target:expr, $err:expr, $model:expr) => {
        fail_stage!($ctx, $target, $err, $model, 0)
    };
    ($ctx:expr, $target:expr, $err:expr, $model:expr, $status:expr) => {{
        let combo = $ctx
            .combo
            .as_ref()
            .ok_or_else(|| CoreError::Internal("missing combo in pipeline context".into()))?;
        let fail_ctx = FailureContext {
            proxy_url: None,
            proxy_status: None,
            attempt: $ctx.current_target_attempt,
            race_size: $ctx.race_size,
            err: $err,
            started: $ctx.started.unwrap_or_else(std::time::Instant::now),
            model: $model,
            connect_ms: None,
            ttft_ms: None,
            status_code: $status,
        };
        Ok($ctx
            .pipeline
            .record_and_fail($ctx.req.clone(), combo, $target, fail_ctx)
            .await)
    }};
    (with_trace; $ctx:expr, $target:expr, $err:expr, $model:expr, $status:expr) => {{
        let combo = $ctx
            .combo
            .as_ref()
            .ok_or_else(|| CoreError::Internal("missing combo in pipeline context".into()))?;
        let fail_ctx = FailureContext {
            proxy_url: None,
            proxy_status: None,
            attempt: $ctx.current_target_attempt,
            race_size: $ctx.race_size,
            err: $err,
            started: $ctx.started.unwrap_or_else(std::time::Instant::now),
            model: $model,
            connect_ms: None,
            ttft_ms: None,
            status_code: $status,
        };
        Ok($ctx
            .pipeline
            .record_and_fail_with_trace_id(
                $ctx.req.clone(),
                combo,
                $target,
                fail_ctx,
                $ctx.trace_id.clone(),
            )
            .await)
    }};
}

#[derive(Clone, Copy)]
pub struct OAuthRefreshStage;

impl PipelineStage for OAuthRefreshStage {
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
        try_proactive_oauth_refresh(&ctx.pipeline, current).await;
        next.execute(ctx).await
    }
}

async fn try_proactive_oauth_refresh(
    pipeline: &crate::Pipeline,
    current: &mut crate::context::ResolvedTarget,
) {
    let Some(account_id) = current.target.account_id else {
        return;
    };
    let Some(custom_meta) = current.custom_meta.as_deref_mut() else {
        return;
    };
    let Some(refresh_token) = custom_meta.maybe_refresh.as_ref() else {
        return;
    };
    let Some(registry) = pipeline.config.oauth_provider_registry.as_ref() else {
        return;
    };

    let provider_id_str = current.target.provider_id.as_str();
    tracing::info!(
        account = account_id.0,
        provider = provider_id_str,
        "pipeline: proactive OAuth token refresh"
    );
    let refresh_res = match pipeline.db_pool.as_ref() {
        Some(pool) => {
            registry
                .refresh_and_store(
                    provider_id_str,
                    refresh_token,
                    &pipeline.config.upstream_client,
                    account_id,
                    Some(pool),
                    &pipeline.config.master_key,
                )
                .await
        }
        None => {
            registry
                .refresh_and_store_shared(
                    provider_id_str,
                    refresh_token,
                    &pipeline.config.upstream_client,
                    account_id,
                    &pipeline.conn,
                    &pipeline.config.master_key,
                )
                .await
        }
    };
    match refresh_res {
        Ok(token) => {
            custom_meta.access_token = token.access_token;
            custom_meta.maybe_refresh = None;
        }
        Err(e) => {
            tracing::warn!(
                account = account_id.0,
                provider = provider_id_str,
                error = %e,
                "pipeline: proactive OAuth refresh failed, continuing with existing token"
            );
            custom_meta.maybe_refresh = None;
        }
    }
}

#[derive(Clone, Copy)]
pub struct TimeoutResolutionStage;

#[cfg(test)]
pub(crate) fn apply_predictive_ttft_budget(
    pipeline: &crate::Pipeline,
    req: &crate::PipelineRequest,
    attempt_trace: (&str, u64),
    target: &openproxy_types::combos::ComboTarget,
    model: &openproxy_types::models::Model,
    resolved: crate::timeouts::Timeouts,
) -> crate::timeouts::Timeouts {
    let session_hash = crate::session_affinity::SessionAffinityRegistry::extract_session_hash(req);
    apply_predictive_budgets(
        pipeline,
        req,
        (attempt_trace.0, attempt_trace.1, session_hash),
        None,
        target,
        model,
        resolved,
    )
}

/// Adaptive budgets for one target (see `crate::latency_budget`): shortens
/// the resolved TTFT to the learned per-bucket budget (the larger of
/// `mean + 3σ` and the empirical p99, plus a 1s margin) of recent successful
/// requests of the same (provider, model_row), and the resolved idle_chunk
/// timeout to the learned inter-chunk gap budget
/// (`latency_budget::chunk_budget`). No provider is excluded:
/// antigravity's resolved timeout already carries the 120s thinking floor,
/// which acts as the natural ceiling - a thinking target whose learned
/// budget reaches it is simply not predicted, while fast non-thinking
/// targets get cut promptly when they hang. The predictor only shortens:
/// model overrides and provider floors act as hard ceilings, and cuts relax
/// the next budget by 1.5x (anti-starvation, see the executor retry loop).
/// A phase explicitly pinned by the combo is a deadline, not a ceiling
/// for prediction. Skip its lookup and telemetry independently of the other.
fn apply_predictive_budgets(
    pipeline: &crate::Pipeline,
    req: &crate::PipelineRequest,
    attempt_trace: (&str, u64, Option<u64>),
    overrides: Option<&openproxy_types::combos::ComboTimeoutOverrides>,
    target: &openproxy_types::combos::ComboTarget,
    model: &openproxy_types::models::Model,
    mut resolved: crate::timeouts::Timeouts,
) -> crate::timeouts::Timeouts {
    let (trace_id, attempt_elapsed_ms, session_hash) = attempt_trace;
    let provider_str = target.provider_id.as_str();
    if overrides.is_none_or(|o| o.ttft_ms.is_none()) {
        // TTFT prediction only needs the logarithmic prompt-size bucket, not a
        // billing-grade count. Borrow the effective messages (no deep clone) and
        // use the allocation-free bucket hint instead of running a BPE tokenizer
        // on every attempt.
        let effective_messages: &[openproxy_types::OpenAIMessage] = req
            .compressed_messages
            .get()
            .and_then(|opt| opt.as_deref())
            .unwrap_or(&req.openai_request.messages);
        let est_prompt_tokens =
            openproxy_compression::token_estimate::estimate_prompt_tokens_bucket_hint(
                effective_messages,
            )
            .max(1);
        let budget_ms = pipeline.latency_budget.ttft_budget_ms(
            provider_str,
            model.row_id,
            session_hash,
            est_prompt_tokens,
            resolved.ttft.as_millis() as u64,
            // The shared connection is only locked in sync mode (no DB pool,
            // i.e. tests); in production the hot path never touches it
            // (correction 4).
            Some(&pipeline.conn),
        );
        if let Some(budget_ms) = budget_ms
            && (budget_ms as u128) < resolved.ttft.as_millis()
        {
            openproxy_types::emit_stage_event!(
                request_id: req.request_id,
                trace_id: trace_id,
                stage: "predictive_ttft_budget",
                elapsed_ms: attempt_elapsed_ms,
                api_key_id: req.api_key_id,
                session_hash: session_hash,
                provider_id: provider_str.to_string(),
                upstream_model_id: model.model_id.as_str().to_string(),
            );
            tracing::debug!(
                target_id = target.id.0,
                provider = %provider_str,
                model_row_id = model.row_id.0,
                est_prompt_tokens,
                budget_ms,
                resolved_ms = resolved.ttft.as_millis() as u64,
                "adaptive ttft budget applied"
            );
            resolved.ttft = std::time::Duration::from_millis(budget_ms);
        }
    }
    // Learned idle-chunk budget (streaming): same engine, gap distribution.
    // No prompt-size bucketing, so no token estimate is involved. Only
    // shortens the resolved idle_chunk timeout, never lengthens it.
    if overrides.is_none_or(|o| o.idle_chunk_ms.is_none())
        && let Some(budget_ms) = pipeline.latency_budget.idle_chunk_budget_ms(
            provider_str,
            model.row_id,
            session_hash,
            resolved.idle_chunk.as_millis() as u64,
            Some(&pipeline.conn),
        )
        && (budget_ms as u128) < resolved.idle_chunk.as_millis()
    {
        openproxy_types::emit_stage_event!(
            request_id: req.request_id,
            trace_id: trace_id,
            stage: "predictive_idle_chunk_budget",
            elapsed_ms: attempt_elapsed_ms,
            api_key_id: req.api_key_id,
            session_hash: session_hash,
            provider_id: provider_str.to_string(),
            upstream_model_id: model.model_id.as_str().to_string(),
        );
        tracing::debug!(
            target_id = target.id.0,
            provider = %provider_str,
            model_row_id = model.row_id.0,
            budget_ms,
            resolved_ms = resolved.idle_chunk.as_millis() as u64,
            "adaptive idle chunk budget applied"
        );
        resolved.idle_chunk = std::time::Duration::from_millis(budget_ms);
    }
    resolved
}

impl PipelineStage for TimeoutResolutionStage {
    async fn execute(
        &self,
        ctx: &mut PipelineContext,
        next: PipelineNext<'_>,
    ) -> Result<PipelineResult, CoreError> {
        let current = ctx.current_target.as_ref().ok_or_else(|| {
            CoreError::Internal("missing current_target in pipeline context".into())
        })?;
        let cloned_model = current.model.clone();
        let model = &cloned_model;

        let model_overrides =
            match ModelTimeoutOverrides::from_json(model.timeout_overrides_json.as_deref()) {
                Ok(o) => o,
                Err(e) => return fail_stage!(ctx, &current.target, &e, Some(model)),
            };

        let mut resolved_timeouts =
            timeouts::resolve(&ctx.pipeline.config.defaults, Some(&model_overrides));

        let provider_str = current.target.provider_id.as_str();
        if provider_str == "antigravity" || provider_str == "agy" {
            resolved_timeouts = timeouts::apply_antigravity_floor(resolved_timeouts);
        } else if provider_str == "codex" {
            resolved_timeouts = timeouts::apply_codex_floor(resolved_timeouts);
        }
        let combo_overrides = ctx
            .combo
            .as_ref()
            .and_then(|c| c.timeout_overrides.as_deref());
        resolved_timeouts = resolved_timeouts.with_combo_overrides(combo_overrides);

        // execute_single creates a fresh context for each attempt; the outer
        // executor never owns these deadlines. Feed cuts back before returning.
        let ttft_ceiling = resolved_timeouts.ttft;
        ctx.idle_ceiling_ms = Some(resolved_timeouts.idle_chunk.as_millis() as u64);

        resolved_timeouts = apply_predictive_budgets(
            &ctx.pipeline,
            &ctx.req,
            (
                &ctx.trace_id,
                ctx.started.map_or(0, |s| s.elapsed().as_millis() as u64),
                ctx.session_hash(),
            ),
            combo_overrides,
            &current.target,
            model,
            resolved_timeouts,
        );

        tracing::debug!(
            target_id = current.target.id.0,
            provider = %current.target.provider_id,
            model = %model.model_id.as_str(),
            total_ms = resolved_timeouts.total.as_millis() as u64,
            "resolved timeouts for target"
        );

        ctx.resolved_timeouts = Some(resolved_timeouts);
        let result = next.execute(ctx).await?;
        if resolved_timeouts.ttft < ttft_ceiling
            && let Some(error) = result.error.as_ref()
        {
            note_predictive_ttft_cut(ctx, error, resolved_timeouts.ttft);
        }
        Ok(result)
    }
}

fn note_predictive_ttft_cut(ctx: &PipelineContext, error: &CoreError, budget: std::time::Duration) {
    let CoreError::UpstreamTimeout { phase, ms } = error else {
        return;
    };
    if !matches!(phase.as_str(), "ttft" | "headers") || *ms != budget.as_millis() as u64 {
        return;
    }
    if let Some(current) = &ctx.current_target {
        ctx.pipeline.latency_budget.note_censored(
            current.target.provider_id.as_str(),
            current.model.row_id,
            ctx.session_hash(),
            *ms,
        );
    }
}

pub(crate) mod dispatch;
pub(crate) mod formatting;
pub(crate) mod prefix;

pub use dispatch::{CustomAdapterStage, DispatchStage};
pub use formatting::FormattingStage;

#[cfg(test)]
#[path = "../../tests/unit/stages__stream_policy_tests.rs"]
mod stream_policy_tests;

#[cfg(test)]
#[path = "../../tests/unit/stages__target__prefix_tests.rs"]
mod prefix_tests;

#[cfg(test)]
#[path = "../../tests/unit/stages__pin_tests.rs"]
mod pin_tests;

#[cfg(test)]
#[path = "../../tests/unit/stages__target_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "../../tests/unit/stages__latency_budget_stage_tests.rs"]
mod latency_budget_tests;
