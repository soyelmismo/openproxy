mod helpers;
mod race;
mod retry;
mod rotation_budget;
#[cfg(test)]
mod tests;

use helpers::{check_client_cancellation, finalize_exhausted_combo, should_skip_preventive_target};
use race::try_initial_race;
use retry::run_target_with_retries;

use crate::PipelineResult;
use crate::context::PipelineContext;
use crate::stage::PipelineStage;
use openproxy_types::TargetExecutionId;
use openproxy_types::combos::ComboTarget;
use openproxy_types::error::CoreError;

#[derive(Clone, Copy)]
pub struct UpstreamExecutorStage;

impl PipelineStage for UpstreamExecutorStage {
    async fn execute(
        &self,
        ctx: &mut PipelineContext,
        _next: crate::stage::PipelineNext<'_>,
    ) -> Result<PipelineResult, CoreError> {
        let (combo, to_run, race_size) = extract_execution_plan(ctx)?;
        let _rotation_budget = combo
            .timeout_overrides
            .as_deref()
            .and_then(|o| o.rotation_budget_ms)
            .map(|ms| rotation_budget::RotationBudget::start(&mut ctx.req, ms));
        let (last_result, failed_targets, failed_models) =
            match evaluate_initial_race(ctx, &combo, &to_run, race_size).await {
                InitialRaceOutcome::Finished(res) => return Ok(res),
                InitialRaceOutcome::Exhausted {
                    last_result,
                    failed_targets,
                    failed_models,
                } => (last_result, failed_targets, failed_models),
            };

        execute_sequential_targets(
            ctx,
            &combo,
            &to_run,
            race_size,
            last_result,
            failed_targets,
            failed_models,
        )
        .await
    }
}

enum InitialRaceOutcome {
    /// Final outcome, including a committed partial stream that cannot retry.
    Finished(PipelineResult),
    Exhausted {
        last_result: Option<PipelineResult>,
        failed_targets: std::collections::HashSet<TargetExecutionId>,
        failed_models: std::collections::HashSet<openproxy_types::ids::ModelRowId>,
    },
}

#[inline]
fn target_has_failed(
    failed_targets: &std::collections::HashSet<TargetExecutionId>,
    target: &ComboTarget,
) -> bool {
    failed_targets.contains(&TargetExecutionId::from_target(target))
        || failed_targets.contains(&TargetExecutionId::new(target.id, None))
}

enum TargetLoopOutcome {
    Finish(PipelineResult),
    Continue(Option<PipelineResult>),
    Skip,
}

pub(crate) fn is_delegated_margin_provider(provider: &str) -> bool {
    provider == "upstreamy"
}

fn extract_execution_plan(
    ctx: &mut PipelineContext,
) -> Result<
    (
        openproxy_types::Combo,
        Vec<crate::context::ResolvedTarget>,
        usize,
    ),
    CoreError,
> {
    let Some(combo) = ctx.combo.clone() else {
        return Err(CoreError::Validation("No combo resolved".to_string()));
    };
    let to_run = std::mem::take(&mut ctx.targets);
    if to_run.is_empty() {
        return Err(CoreError::NoHealthyTargets(combo.id.0));
    }

    let race_size = if to_run
        .iter()
        .any(|t| is_delegated_margin_provider(t.target.provider_id.as_str()))
    {
        // Concurrent lanes can dispatch before we know whether this one charged.
        1
    } else {
        (combo.race_size as usize)
            .min(to_run.len())
            .min(ctx.pipeline.config.racing.max_race_size as usize)
    };

    Ok((combo, to_run, race_size))
}

async fn evaluate_initial_race(
    ctx: &mut PipelineContext,
    combo: &openproxy_types::Combo,
    to_run: &[crate::context::ResolvedTarget],
    race_size: usize,
) -> InitialRaceOutcome {
    match try_initial_race(ctx, combo, to_run, race_size).await {
        Some(outcome)
            if outcome.result.error.is_none()
                || ctx.req.has_stream_output()
                || matches!(outcome.result.error, Some(CoreError::Cancelled(_))) =>
        {
            InitialRaceOutcome::Finished(outcome.result)
        }
        Some(outcome) => InitialRaceOutcome::Exhausted {
            last_result: Some(outcome.result),
            failed_targets: outcome.failed_targets,
            failed_models: outcome.failed_models,
        },
        None => InitialRaceOutcome::Exhausted {
            last_result: None,
            failed_targets: std::collections::HashSet::new(),
            failed_models: std::collections::HashSet::new(),
        },
    }
}

pub(super) async fn execute_sequential_targets(
    ctx: &mut PipelineContext,
    combo: &openproxy_types::Combo,
    to_run: &[crate::context::ResolvedTarget],
    race_size: usize,
    mut last_result: Option<PipelineResult>,
    mut failed_targets: std::collections::HashSet<TargetExecutionId>,
    mut failed_models: std::collections::HashSet<openproxy_types::ids::ModelRowId>,
) -> Result<PipelineResult, CoreError> {
    let mut overall_attempt: u8 = (failed_targets.len() as u8).saturating_add(1);
    let mut failed_provider_models: std::collections::HashSet<(
        openproxy_types::ProviderId,
        openproxy_types::ids::ModelRowId,
    )> = std::collections::HashSet::new();

    for (idx, target) in to_run.iter().enumerate() {
        if target_has_failed(&failed_targets, &target.target) {
            tracing::info!(
                combo_id = combo.id.0,
                target_id = target.target.id.0,
                account_id = ?target.target.account_id,
                provider = %target.target.provider_id,
                "skipping target that already failed in this request"
            );
            continue;
        }
        if let Some(m) = target.target.model_row_id {
            let is_same_target_rotation = idx > 0
                && to_run[..idx]
                    .iter()
                    .any(|prev| prev.target.id == target.target.id);
            let has_untried_account = target
                .target
                .account_id
                .is_some_and(|aid| !failed_targets.iter().any(|ft| ft.account_id == Some(aid)));

            if !is_same_target_rotation {
                if failed_models.contains(&m) {
                    tracing::info!(
                        combo_id = combo.id.0,
                        target_id = target.target.id.0,
                        account_id = ?target.target.account_id,
                        model_row_id = m.0,
                        provider = %target.target.provider_id,
                        "skipping target whose model already failed in this request"
                    );
                    continue;
                }
                if !has_untried_account
                    && failed_provider_models.contains(&(target.target.provider_id.clone(), m))
                {
                    tracing::info!(
                        combo_id = combo.id.0,
                        target_id = target.target.id.0,
                        account_id = ?target.target.account_id,
                        model_row_id = m.0,
                        provider = %target.target.provider_id,
                        "skipping target whose provider+model already failed with request error"
                    );
                    continue;
                }
            }
        }

        match execute_single_target_step(ctx, combo, to_run, idx, race_size, &mut overall_attempt)
            .await
        {
            TargetLoopOutcome::Finish(res) => return Ok(res),
            TargetLoopOutcome::Continue(res) => {
                if let Some(ref r) = res
                    && let Some(ref err) = r.error
                {
                    check_and_handle_thread_errors(ctx, &target.target, err);
                }
                if let Some(ref r) = res
                    && let Some(ref err) = r.error
                    && (crate::pipeline::is_upstream_health_issue(err) || err.is_hard_skip())
                {
                    failed_targets.insert(TargetExecutionId::from_target(&target.target));
                    if let Some(m) = target.target.model_row_id {
                        let has_remaining_accounts = to_run[idx + 1..].iter().any(|next| {
                            next.target.id == target.target.id
                                && !target_has_failed(&failed_targets, &next.target)
                        });
                        if !has_remaining_accounts {
                            if crate::pipeline::is_model_wide_failure(&target.target, err) {
                                failed_models.insert(m);
                            }
                            if matches!(err, CoreError::UpstreamError { status: 400, .. })
                                || err.upstream_error_class()
                                    == Some(openproxy_types::UpstreamErrorClass::InvalidPayload)
                                || err.upstream_error_class()
                                    == Some(openproxy_types::UpstreamErrorClass::MalformedToolCall)
                            {
                                failed_provider_models
                                    .insert((target.target.provider_id.clone(), m));
                            }
                        }
                    }
                }
                last_result = res;
            }
            TargetLoopOutcome::Skip => {}
        }
    }

    finalize_exhausted_combo(ctx, combo.id.0, to_run.len(), last_result).await
}

fn check_and_handle_thread_errors(
    ctx: &PipelineContext,
    target: &openproxy_types::ComboTarget,
    err: &CoreError,
) {
    if target.provider_id.as_str() != "claude-code" {
        return;
    }
    let CoreError::UpstreamError { status, body, .. } = err else {
        return;
    };
    let canonical = crate::stages::target_headers::session::resolve_canonical_session(
        &ctx.req.request_headers,
        &ctx.req.openai_request,
    );
    if *status == 404
        || body.contains("thread_not_found")
        || body.contains("thread_fingerprint_mismatch")
        || body.contains("thread_already_continued")
        || body.contains("previous_message_id_invalid")
    {
        ctx.pipeline.message_threads.invalidate(&canonical);
    } else if body.contains("thread_unsupported_request") {
        ctx.pipeline.message_threads.mark_stateless(&canonical);
    }
}

async fn execute_single_target_step(
    ctx: &mut PipelineContext,
    combo: &openproxy_types::Combo,
    to_run: &[crate::context::ResolvedTarget],
    idx: usize,
    race_size: usize,
    overall_attempt: &mut u8,
) -> TargetLoopOutcome {
    let target = &to_run[idx];
    if let Some(disc) = check_client_cancellation(ctx, combo.id.0, target) {
        return TargetLoopOutcome::Finish(disc);
    }
    let delegated_margin = is_delegated_margin_provider(target.target.provider_id.as_str());
    if delegated_margin && *overall_attempt > 3 {
        return TargetLoopOutcome::Skip;
    }
    let now_ms = crate::predictive_rate_limit::PredictiveRateLimiter::now_ms();
    let target_key =
        crate::predictive_rate_limit::PredictiveRateLimiter::compute_target_key(&target.target);
    let remaining = &to_run[idx + 1..];
    if should_skip_preventive_target(
        &ctx.pipeline.predictive_limiter,
        ctx.pipeline
            .provider_rate_limit_enabled(&target.target.provider_id),
        combo,
        target,
        target_key,
        remaining,
        now_ms,
    ) {
        let skip_trace_id = format!("{}:{}", ctx.req.trace_id, *overall_attempt);
        ctx.pipeline
            .tracker
            .record_predictive_skipped_row(&ctx.req, combo, target, *overall_attempt)
            .await;
        *overall_attempt = overall_attempt.saturating_add(1);
        openproxy_types::emit_stage_event!(
            request_id: ctx.req.request_id,
            trace_id: skip_trace_id,
            stage: "predict_skipped",
            elapsed_ms: 0,
            session_hash: crate::session_affinity::SessionAffinityRegistry::extract_session_hash(&ctx.req),
            provider_id: target.target.provider_id.0.as_str(),
            upstream_model_id: target.model.model_id.0.as_str(),
            error: "predictive rate limit: skipped to avoid 429",
            endpoint_kind: ctx.req.endpoint_kind,
            api_key_id: ctx.req.api_key_id,
        );
        return TargetLoopOutcome::Skip;
    }

    if combo.preventive_rate_limit
        && ctx
            .pipeline
            .provider_rate_limit_enabled(&target.target.provider_id)
    {
        let _ = ctx
            .pipeline
            .predictive_limiter
            .acquire_key(target_key, now_ms);
    }

    let step =
        run_target_with_retries(ctx, combo, target, race_size, to_run.len(), overall_attempt).await;
    *overall_attempt = overall_attempt.saturating_add(1);
    if ctx.req.has_stream_output() {
        return TargetLoopOutcome::Finish(match step {
            TargetStepResult::Success(r)
            | TargetStepResult::ClientDisconnected(r)
            | TargetStepResult::Failed(r) => r,
        });
    }
    match step {
        TargetStepResult::Success(r) => TargetLoopOutcome::Finish(r),
        // Una cancelación del watchdog es terminal: el presupuesto de rotación ya
        // está agotado, así que rotar sólo consumiría más tiempo del cliente.
        TargetStepResult::ClientDisconnected(r) => TargetLoopOutcome::Finish(r),
        TargetStepResult::Failed(r) if matches!(r.error, Some(CoreError::Cancelled(_))) => {
            TargetLoopOutcome::Finish(r)
        }
        TargetStepResult::Failed(r) if delegated_margin => {
            ctx.pipeline
                .tracker
                .mark_client_response(r.usage_tuple)
                .await;
            TargetLoopOutcome::Finish(r)
        }
        TargetStepResult::Failed(r) => TargetLoopOutcome::Continue(Some(r)),
    }
}

pub(super) enum TargetStepResult {
    Success(PipelineResult),
    ClientDisconnected(PipelineResult),
    Failed(PipelineResult),
}

pub(super) async fn execute_single_target(
    ctx: &PipelineContext,
    combo: &openproxy_types::Combo,
    target: &crate::context::ResolvedTarget,
    attempt: u8,
    race_size: usize,
    total_targets: usize,
) -> PipelineResult {
    let cancel_tok = openproxy_adapters::upstream::CancellationToken::new();
    ctx.pipeline
        .execute_single(crate::SingleExecutionParams {
            req: ctx.req.clone(),
            combo,
            resolved_target: target,
            attempt,
            race_size: race_size as u8,
            total_targets: total_targets as u8,
            race_cancel: &cancel_tok,
        })
        .await
}
