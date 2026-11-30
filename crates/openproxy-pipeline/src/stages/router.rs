use crate::PipelineResult;
use crate::context::PipelineContext;
use crate::stage::PipelineStage;
use openproxy_types::combos::ComboTarget;
use openproxy_types::error::CoreError;

#[derive(Clone, Copy)]
pub struct RouterStage;

async fn resolve_initial_targets(
    ctx: &PipelineContext,
    combo: &openproxy_types::combos::Combo,
) -> Result<Vec<ComboTarget>, CoreError> {
    let targets = ctx
        .pipeline
        .resolve_targets(combo, ctx.req.targets_override.as_deref())
        .await?;
    ctx.pipeline.flatten_targets(&combo.id, targets).await
}

fn partition_healthy_targets(
    circuit_breaker: &crate::circuit_breaker::CircuitBreakerRegistry,
    flat_targets: Vec<ComboTarget>,
    combo_id: i64,
) -> Vec<ComboTarget> {
    // Keep primary and reserve tiers separated: healthy primaries -> parked primaries -> healthy reserves -> parked reserves.
    let (primaries, reserves): (Vec<ComboTarget>, Vec<ComboTarget>) =
        flat_targets.into_iter().partition(|t| !t.reserve);
    let (prim_ok, prim_parked): (Vec<ComboTarget>, Vec<ComboTarget>) = primaries
        .into_iter()
        .partition(|t| circuit_breaker.is_target_healthy(t));
    let (res_ok, res_parked): (Vec<ComboTarget>, Vec<ComboTarget>) = reserves
        .into_iter()
        .partition(|t| circuit_breaker.is_target_healthy(t));

    if prim_ok.is_empty()
        && res_ok.is_empty()
        && (!prim_parked.is_empty() || !res_parked.is_empty())
    {
        tracing::warn!(
            combo_id = combo_id,
            parked = prim_parked.len() + res_parked.len(),
            "all targets' accounts unhealthy in circuit_breaker; falling through to pre-CB dispatch"
        );
    }

    let mut combined = prim_ok;
    combined.extend(prim_parked);
    combined.extend(res_ok);
    combined.extend(res_parked);
    combined
}

async fn try_repopulate_targets(
    ctx: &PipelineContext,
    combo: &openproxy_types::combos::Combo,
) -> Result<Vec<ComboTarget>, CoreError> {
    if ctx.attempt != 1 || ctx.pipeline.auto_populate_if_empty(combo).await? == 0 {
        return Ok(Vec::new());
    }
    let targets = ctx
        .pipeline
        .resolve_targets(combo, ctx.req.targets_override.as_deref())
        .await?;
    let flat_targets = ctx.pipeline.flatten_targets(&combo.id, targets).await?;
    Ok(flat_targets
        .into_iter()
        .filter(|t| ctx.pipeline.circuit_breaker.is_target_healthy(t))
        .collect())
}

impl PipelineStage for RouterStage {
    async fn execute(
        &self,
        ctx: &mut PipelineContext,
        next: crate::stage::PipelineNext<'_>,
    ) -> Result<PipelineResult, CoreError> {
        let combo = ctx.pipeline.load_combo(&ctx.req).await?;
        ctx.combo = Some(combo.clone());

        let flat_targets = resolve_initial_targets(ctx, &combo).await?;
        let mut eligible =
            partition_healthy_targets(&ctx.pipeline.circuit_breaker, flat_targets, combo.id.0);

        if eligible.is_empty() {
            eligible = try_repopulate_targets(ctx, &combo).await?;
        }

        if eligible.is_empty() {
            return Err(CoreError::NoHealthyTargets(combo.id.0));
        }

        let mut resolved = ctx.pipeline.resolve_combo_targets_full(eligible).await;
        if resolved.is_empty() {
            return Err(CoreError::NoHealthyTargets(combo.id.0));
        }

        // Modality gate: a combo advertises the union of its leaves'
        // capabilities, so a media request must not be routed to a text-only
        // hop that would answer with a non-retryable 400.
        let required =
            crate::stages::modality::request_required_modalities(&ctx.req.openai_request);
        if required.any() {
            // A per-combo override wins over the global setting: some combos
            // exist precisely to probe whether a text-only model now accepts
            // images, and the operator must be able to opt out per combo.
            let gate_config = crate::stages::modality::effective_config(
                ctx.pipeline.config.modality_routing,
                combo.modality_gate,
            );
            let filtered = crate::stages::modality::filter_targets_for_modalities(
                resolved,
                required,
                gate_config,
            );
            if filtered.is_empty() {
                return Err(CoreError::NoHealthyTargets(combo.id.0));
            }
            resolved = filtered;
        }

        let is_decision_mode =
            combo.priority_mode == openproxy_types::combos::PriorityMode::Decision;
        let mut session_hash = None;

        if is_decision_mode {
            let should_reset =
                crate::session_affinity::SessionAffinityRegistry::should_reset(&ctx.req);
            session_hash =
                crate::session_affinity::SessionAffinityRegistry::extract_session_hash(&ctx.req);

            let mut current_pinned_id = None;
            if !should_reset && let Some(hash) = session_hash {
                let key = crate::session_affinity::SessionAffinityKey {
                    api_key_id: ctx.req.api_key_id,
                    session_hash: hash,
                    combo_id: combo.id,
                };
                if let Some(pinned_id) = ctx.pipeline.session_affinity.get(key) {
                    if resolved.iter().any(|rt| rt.target.id == pinned_id) {
                        current_pinned_id = Some(pinned_id);
                        ctx.combo_walk_log
                            .push(format!("session_affinity:active={}", pinned_id.0));
                    } else {
                        ctx.pipeline.session_affinity.invalidate(&key);
                        tracing::warn!(
                            combo_id = combo.id.0,
                            pinned_target = pinned_id.0,
                            "session affinity invalidated: pinned target is unhealthy or absent"
                        );
                    }
                }
            }

            crate::stages::decision::apply_decision_routing(
                ctx,
                &combo,
                &mut resolved,
                current_pinned_id,
            )
            .await;
        }

        ctx.targets = resolved;
        let res = next.execute(ctx).await?;

        if is_decision_mode
            && res.error.is_none()
            && matches!(res.status_code, 200..=299)
            && let Some(hash) = session_hash
        {
            let successful_target_id = res
                .usage_tuple
                .as_ref()
                .map(|(_, _, tid)| *tid)
                .or_else(|| ctx.targets.first().map(|rt| rt.target.id));

            if let Some(tid) = successful_target_id {
                let key = crate::session_affinity::SessionAffinityKey {
                    api_key_id: ctx.req.api_key_id,
                    session_hash: hash,
                    combo_id: combo.id,
                };
                ctx.pipeline.session_affinity.set(key, tid);
            }
        }

        Ok(res)
    }
}

#[cfg(test)]
#[path = "../../tests/unit/stages__router.rs"]
mod tests;
