use crate::PipelineResult;
use crate::context::PipelineContext;
use crate::stage::PipelineStage;
use openproxy_types::combos::ComboTarget;
use openproxy_types::error::CoreError;

#[derive(Clone, Copy)]
pub struct RouterStage;

async fn route_and_resolve_single_blocking(
    ctx: &PipelineContext,
) -> Result<
    (
        openproxy_types::combos::Combo,
        Vec<crate::context::ResolvedTarget>,
    ),
    CoreError,
> {
    let combo_override = ctx.req.combo_override.clone();
    let combo_id = ctx.req.combo_id;
    let targets_override = ctx.req.targets_override.clone();
    let attempt = ctx.attempt;
    let rr_counters = std::sync::Arc::clone(&ctx.pipeline.rr_counters);
    let selection_registry = std::sync::Arc::clone(&ctx.pipeline.selection_registry);
    let circuit_breaker = ctx.pipeline.circuit_breaker.clone();
    let master_key = std::sync::Arc::clone(&ctx.pipeline.config.master_key);
    let oauth_registry = ctx
        .pipeline
        .config
        .oauth_provider_registry
        .as_ref()
        .map(std::sync::Arc::clone);
    let defaults = crate::execution::CooldownConfigDefaults {
        cooldown_secs: ctx.pipeline.config.cooldown_secs,
        cooldown_max_secs: ctx.pipeline.config.cooldown_max_secs,
        cooldown_factor: ctx.pipeline.config.cooldown_factor,
    };

    ctx.pipeline
        .async_repo()
        .run(move |repo| {
            let combo = match combo_override {
                Some(c) => c,
                None => repo
                    .load_combo(combo_id)?
                    .ok_or(CoreError::ComboNotFound(combo_id.0))?,
            };
            let targets = crate::execution::resolve_targets_blocking(
                repo,
                &combo,
                targets_override.clone(),
                &rr_counters,
                &selection_registry,
            )?;
            let flat_targets = if targets.iter().any(|t| t.sub_combo_id.is_some()) {
                crate::execution::flatten_sub_combos(repo, combo.id, targets)?
            } else {
                targets
            };
            let mut eligible =
                partition_healthy_targets(&circuit_breaker, flat_targets, combo.id.0);

            if eligible.is_empty()
                && attempt == 1
                && crate::execution::do_auto_populate(repo, combo.id, &combo.name)? > 0
            {
                let repop_targets = crate::execution::resolve_targets_blocking(
                    repo,
                    &combo,
                    targets_override,
                    &rr_counters,
                    &selection_registry,
                )?;
                let repop_flat = if repop_targets.iter().any(|t| t.sub_combo_id.is_some()) {
                    crate::execution::flatten_sub_combos(repo, combo.id, repop_targets)?
                } else {
                    repop_targets
                };
                eligible = repop_flat
                    .into_iter()
                    .filter(|t| circuit_breaker.is_target_healthy(t))
                    .collect();
            }

            if eligible.is_empty() {
                return Err(CoreError::NoHealthyTargets(combo.id.0));
            }

            let resolved = crate::execution::resolve_combo_targets_full_blocking(
                repo,
                eligible,
                master_key.as_ref(),
                oauth_registry.as_deref(),
                defaults,
            );
            if resolved.is_empty() {
                return Err(CoreError::NoHealthyTargets(combo.id.0));
            }
            Ok((combo, resolved))
        })
        .await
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

impl PipelineStage for RouterStage {
    async fn execute(
        &self,
        ctx: &mut PipelineContext,
        next: crate::stage::PipelineNext<'_>,
    ) -> Result<PipelineResult, CoreError> {
        let (combo, mut resolved) = route_and_resolve_single_blocking(ctx).await?;
        ctx.combo = Some(combo.clone());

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
            session_hash = ctx.session_hash();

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
