//! Decision Routing Stage for combos using System One (Jev / Laya) models.
//!
//! Evaluates prompt complexity and semantic requirements against the
//! candidate targets' user-defined descriptions and re-orders them, placing
//! the optimal model at index 0.

use crate::context::{PipelineContext, ResolvedTarget};
use openproxy_adapters::{ProviderAdapter, upstream::UpstreamRequest};
use openproxy_types::ids::ComboTargetId;
use openproxy_types::systemone::{
    SystemOneQuestion, SystemOneQuestionType, SystemOneRequest, SystemOneResponse,
};
use openproxy_types::{CoreError, combos::Combo};
use std::collections::HashMap;
use std::time::Duration;

pub const DEFAULT_DECISION_TIMEOUT_MS: u64 = 100;
pub const MAX_PROMPT_CHARS: usize = 2000;
pub const ELASTIC_HYSTERESIS_MARGIN: f64 = 0.05;
pub const ELASTIC_CONFIDENCE_THRESHOLD: f64 = 0.05;

pub(crate) fn redact_state_text_if_pii(
    ctx: &crate::context::PipelineContext,
    mut raw_state: String,
) -> String {
    let pii_cfg = &ctx.pipeline.config.pii_config;
    if !pii_cfg.pii_enabled || raw_state.is_empty() {
        return raw_state;
    }
    let mut guard = ctx.req.pii_session.lock();
    let session = guard.get_or_insert_with(|| crate::pii::PiiSession::new(pii_cfg.pii_reversible));
    let engine = crate::pii::PiiEngine::new(&pii_cfg.pii_entities);
    let redacted = engine.redact_text(&raw_state, session);
    if ctx.req.zdr {
        openproxy_types::zdr::zeroize_string(&mut raw_state);
    }
    redacted
}

pub fn extract_prompt_state(req: &openproxy_types::OpenAIRequest, max_chars: usize) -> String {
    let mut state = String::new();
    for msg in req.messages.iter().rev() {
        let text = msg.extract_text_cow();
        let trimmed = text.trim();
        if trimmed.is_empty() {
            continue;
        }
        if state.is_empty() {
            state.push_str(trimmed);
        } else {
            let combined = format!("{trimmed}\n{state}");
            state = combined;
        }
        if state.chars().count() >= max_chars {
            break;
        }
    }

    if state.len() > max_chars {
        let mut cut = max_chars;
        while cut > 0 && !state.is_char_boundary(cut) {
            cut -= 1;
        }
        state.truncate(cut);
    }
    state
}

/// Skips inactive targets or models, targets in active cooldown (unless
/// cooldown is disabled on the target or combo), and targets saturated by
/// the predictive rate limit (when predictive skip is on and a healthy
/// alternative exists).
pub fn filter_decision_candidates(
    resolved_targets: &[ResolvedTarget],
    combo: &Combo,
    active_cooldowns: &std::collections::HashSet<ComboTargetId>,
    predictive_limiter: &crate::predictive_rate_limit::PredictiveRateLimiter,
    now_ms: u64,
) -> Vec<(String, String)> {
    let has_any_predictive_healthy = if combo.preventive_rate_limit {
        resolved_targets.iter().any(|rt| {
            if rt.target.reserve || !rt.target.active || !rt.model.active {
                return false;
            }
            if !rt.target.is_cooldown_disabled(combo) && active_cooldowns.contains(&rt.target.id) {
                return false;
            }
            if rt.target.is_cooldown_disabled(combo) {
                return true;
            }
            let key =
                crate::predictive_rate_limit::PredictiveRateLimiter::compute_target_key(&rt.target);
            !predictive_limiter.evaluate_key(key, now_ms).is_saturated()
        })
    } else {
        false
    };

    let mut seen_descriptions = std::collections::HashSet::new();
    resolved_targets
        .iter()
        .filter_map(|rt| {
            if rt.target.reserve {
                return None;
            }
            if !rt.target.active || !rt.model.active {
                tracing::debug!(
                    combo_id = combo.id.0,
                    target_id = rt.target.id.0,
                    "decision routing: candidate excluded (target or model inactive)"
                );
                return None;
            }

            if !rt.target.is_cooldown_disabled(combo) && active_cooldowns.contains(&rt.target.id) {
                tracing::debug!(
                    combo_id = combo.id.0,
                    target_id = rt.target.id.0,
                    "decision routing: candidate excluded (target in active cooldown)"
                );
                return None;
            }

            if combo.preventive_rate_limit
                && !rt.target.is_cooldown_disabled(combo)
                && has_any_predictive_healthy
            {
                let key = crate::predictive_rate_limit::PredictiveRateLimiter::compute_target_key(
                    &rt.target,
                );
                if predictive_limiter.evaluate_key(key, now_ms).is_saturated() {
                    tracing::info!(
                        combo_id = combo.id.0,
                        target_id = rt.target.id.0,
                        provider = %rt.target.provider_id,
                        account_id = ?rt.target.account_id,
                        model_row_id = ?rt.target.model_row_id,
                        "decision routing: candidate excluded due to predictive rate limit saturation"
                    );
                    return None;
                }
            }

            let desc = rt.target.description.as_deref()?.trim();
            if !desc.is_empty() && seen_descriptions.insert(desc) {
                Some((rt.target.id.0.to_string(), desc.to_string()))
            } else {
                None
            }
        })
        .collect()
}

/// Reorders the candidates when the combo uses `PriorityMode::Decision`.
/// Elastic session scaling upscales or downscales with damping towards
/// `current_pinned`.
pub async fn apply_decision_routing(
    ctx: &mut PipelineContext,
    combo: &Combo,
    resolved_targets: &mut Vec<ResolvedTarget>,
    current_pinned: Option<ComboTargetId>,
) {
    if resolved_targets.len() < 2 {
        return;
    }

    let active_cooldowns = if combo.is_cooldown_disabled() {
        std::collections::HashSet::new()
    } else {
        let combo_id = combo.id;
        ctx.pipeline
            .async_repo()
            .run(move |repo| repo.get_active_cooldown_targets(combo_id))
            .await
            .unwrap_or_else(|e| {
                tracing::warn!(
                    combo_id = combo_id.0,
                    "failed to query cooldowns for decision routing: {e}"
                );
                std::collections::HashSet::new()
            })
    };

    let now_ms = crate::predictive_rate_limit::PredictiveRateLimiter::now_ms();

    // A pinned, healthy target is pre-promoted to position 0 so a JEV
    // failure or timeout does not lose it.
    let pinned_is_available = current_pinned.is_some_and(|pid| {
        resolved_targets.iter().any(|rt| {
            !rt.target.reserve
                && rt.target.id == pid
                && rt.target.active
                && rt.model.active
                && (rt.target.is_cooldown_disabled(combo) || !active_cooldowns.contains(&pid))
        })
    });
    let current_pinned = if pinned_is_available {
        current_pinned
    } else {
        None
    };

    if let Some(pinned_id) = current_pinned
        && let Some(pos) = resolved_targets
            .iter()
            .position(|rt| rt.target.id == pinned_id)
    {
        let min_prio = resolved_targets
            .iter()
            .map(|rt| rt.target.priority_order)
            .min()
            .unwrap_or(1);
        let mut winner = resolved_targets.remove(pos);
        winner.target.priority_order = min_prio.saturating_sub(1);
        resolved_targets.insert(0, winner);
    }

    let candidates = filter_decision_candidates(
        resolved_targets,
        combo,
        &active_cooldowns,
        &ctx.pipeline.predictive_limiter,
        now_ms,
    );

    // A categorical choice needs at least 2 described, eligible targets.
    if candidates.len() < 2 {
        tracing::debug!(
            combo_id = combo.id.0,
            candidates = candidates.len(),
            "decision routing skipped: fewer than 2 eligible targets have descriptions"
        );
        return;
    }

    let raw_state = extract_prompt_state(&ctx.req.openai_request, MAX_PROMPT_CHARS);
    if raw_state.is_empty() {
        return;
    }
    let state_text = redact_state_text_if_pii(ctx, raw_state);

    let instructions = if let Some(pinned_id) = current_pinned {
        format!(
            "The current session is actively pinned to target ID '{pinned_id}'. \
            Evaluate the recent query requirements: \
            Prefer to keep '{pinned_id}' if it adequately fulfills the query (preserve session continuity and KV-cache). \
            Only select a different target ID if there is a clear necessity to ESCALATE (significantly higher complexity/code/reasoning required) \
            or DOWNSCALE (pure casual conversation with no technical dependency on previous context)."
        )
    } else {
        "Select the most appropriate target ID to answer this query based on complexity, domain specialization, and requirements.".to_string()
    };

    match query_system_one_choice(
        ctx,
        combo,
        state_text,
        "target_selection",
        instructions,
        candidates,
    )
    .await
    {
        Ok(Some(answer)) => {
            let Some(chosen_target_id_str) = answer.choice.as_deref() else {
                tracing::debug!(
                    combo_id = combo.id.0,
                    "decision router produced no choice answer; keeping default order"
                );
                return;
            };

            let window_secs = combo
                .selection_window_secs
                .unwrap_or(crate::load_balancing::DEFAULT_SELECTION_WINDOW_SECS);

            // Semantic affinity weighted by real-time operational health
            // (success rate, timeouts, latency).
            let effective_choice_str: String = if let Some(ref probs) = answer.probabilities {
                let mut best_target_id = chosen_target_id_str.to_string();
                let mut best_score = -1.0;

                for rt in resolved_targets.iter().filter(|rt| !rt.target.reserve) {
                    let tid_str = rt.target.id.0.to_string();
                    if let Some(&p_sem) = probs.get(&tid_str) {
                        let rep = ctx
                            .pipeline
                            .selection_registry
                            .reputation_score(rt.target.id, window_secs);
                        let score = p_sem * rep;
                        if score > best_score {
                            best_score = score;
                            best_target_id = tid_str;
                        }
                    }
                }

                if best_target_id != chosen_target_id_str {
                    tracing::info!(
                        combo_id = combo.id.0,
                        laya_choice = %chosen_target_id_str,
                        reputation_winner = %best_target_id,
                        "decision router reputation re-rank: promoted healthy candidate over degraded choice"
                    );
                    ctx.combo_walk_log.push(format!(
                        "decision_router:reputation_rerank={best_target_id}<orig={chosen_target_id_str}"
                    ));
                }

                best_target_id
            } else {
                let chosen_tid =
                    openproxy_types::ids::ComboTargetId(chosen_target_id_str.parse().unwrap_or(0));
                let rep = ctx
                    .pipeline
                    .selection_registry
                    .reputation_score(chosen_tid, window_secs);

                if rep < 0.40 {
                    let healthy_alt = resolved_targets
                        .iter()
                        .find(|rt| {
                            !rt.target.reserve
                                && rt.target.id != chosen_tid
                                && ctx
                                    .pipeline
                                    .selection_registry
                                    .reputation_score(rt.target.id, window_secs)
                                    >= 0.70
                        })
                        .map(|rt| rt.target.id.0.to_string());

                    if let Some(alt_id) = healthy_alt {
                        tracing::warn!(
                            combo_id = combo.id.0,
                            degraded_target = %chosen_target_id_str,
                            degraded_reputation = rep,
                            promoted_target = %alt_id,
                            "decision router reputation guard: candidate target degraded; failing over to healthy alternative"
                        );
                        ctx.combo_walk_log.push(format!(
                            "decision_router:reputation_guard_failover={alt_id}<degraded={chosen_target_id_str}"
                        ));
                        alt_id
                    } else {
                        chosen_target_id_str.to_string()
                    }
                } else {
                    chosen_target_id_str.to_string()
                }
            };

            if let Some(pos) = resolved_targets
                .iter()
                .position(|rt| rt.target.id.0.to_string() == effective_choice_str)
            {
                let chosen_target_id = resolved_targets[pos].target.id;
                if current_pinned == Some(chosen_target_id) {
                    tracing::info!(
                        combo_id = combo.id.0,
                        target_id = %effective_choice_str,
                        "decision router confirmed active session target (inertia/keep)"
                    );
                    ctx.combo_walk_log
                        .push(format!("decision_router:keep={effective_choice_str}"));
                } else {
                    if let Some(pinned_id) = current_pinned {
                        let should_switch = if let Some(ref probs) = answer.probabilities {
                            let prob_chosen =
                                probs.get(&effective_choice_str).copied().unwrap_or(0.0);
                            let prob_pinned =
                                probs.get(&pinned_id.0.to_string()).copied().unwrap_or(0.0);
                            let margin = prob_chosen - prob_pinned;
                            if margin < ELASTIC_HYSTERESIS_MARGIN {
                                tracing::info!(
                                    combo_id = combo.id.0,
                                    current_pinned = pinned_id.0,
                                    candidate_target = %effective_choice_str,
                                    prob_chosen = prob_chosen,
                                    prob_pinned = prob_pinned,
                                    margin = margin,
                                    threshold = ELASTIC_HYSTERESIS_MARGIN,
                                    "elastic switch rejected by hysteresis damping: margin below threshold; keeping pinned target"
                                );
                                false
                            } else {
                                true
                            }
                        } else if let Some(confidence) = answer.confidence {
                            if confidence < ELASTIC_CONFIDENCE_THRESHOLD {
                                tracing::info!(
                                    combo_id = combo.id.0,
                                    current_pinned = pinned_id.0,
                                    candidate_target = %effective_choice_str,
                                    confidence = confidence,
                                    threshold = ELASTIC_CONFIDENCE_THRESHOLD,
                                    "elastic switch rejected by hysteresis damping: confidence below threshold; keeping pinned target"
                                );
                                false
                            } else {
                                true
                            }
                        } else {
                            true
                        };

                        if !should_switch {
                            ctx.combo_walk_log
                                .push(format!("decision_router:hysteresis_keep={}", pinned_id.0));
                            return;
                        }
                    }

                    // The candidate must fit the prompt, or the pinned
                    // target stands.
                    let total_chars: usize = ctx
                        .req
                        .openai_request
                        .messages
                        .iter()
                        .map(|m| m.extract_text_cow().len())
                        .sum();
                    let est_tokens = (total_chars / 3) as i64;

                    if let Some(ctx_len) = resolved_targets[pos].model.context_length
                        && est_tokens > (ctx_len * 85 / 100)
                    {
                        tracing::warn!(
                            combo_id = combo.id.0,
                            target = %effective_choice_str,
                            est_tokens = est_tokens,
                            context_length = ctx_len,
                            "elastic switch rejected: estimated context tokens exceed target capacity; keeping current target"
                        );
                        return;
                    }

                    let mut winner = resolved_targets.remove(pos);
                    let min_prio = resolved_targets
                        .iter()
                        .map(|rt| rt.target.priority_order)
                        .min()
                        .unwrap_or(1);
                    winner.target.priority_order = min_prio.saturating_sub(1);
                    resolved_targets.insert(0, winner);

                    tracing::info!(
                        combo_id = combo.id.0,
                        from_target = ?current_pinned.map(|t| t.0),
                        to_target = %effective_choice_str,
                        "decision router elastic switch: updated session target"
                    );
                    ctx.combo_walk_log.push(format!(
                        "decision_router:elastic_switch={effective_choice_str}"
                    ));
                }
            }
        }
        Ok(None) => {
            tracing::debug!(
                combo_id = combo.id.0,
                "decision router produced no choice answer; keeping default order"
            );
        }
        Err(e) => {
            tracing::warn!(
                combo_id = combo.id.0,
                error = %e,
                "decision router query failed or timed out; safely using default priority order"
            );
        }
    }
}

pub(crate) async fn query_system_one_choice(
    ctx: &PipelineContext,
    combo: &Combo,
    state_text: String,
    question_key: &str,
    instructions: String,
    candidates: Vec<(String, String)>,
) -> Result<Option<openproxy_types::systemone::SystemOneAnswer>, CoreError> {
    let mut criteria_map = HashMap::new();
    let mut options_vec = Vec::with_capacity(candidates.len());
    for (id, desc) in candidates {
        criteria_map.insert(id.clone(), desc);
        options_vec.push(id);
    }

    let question = SystemOneQuestion {
        question_type: SystemOneQuestionType::Choice,
        instructions,
        criteria: serde_json::to_value(&criteria_map).ok(),
        options: Some(options_vec),
    };

    let mut questions = std::collections::BTreeMap::new();
    questions.insert(question_key.to_string(), question);

    let decision_model = combo
        .decision_model
        .clone()
        .unwrap_or_else(|| "jev-latest".to_string());

    let mut sys_req = SystemOneRequest {
        state: serde_json::Value::String(state_text),
        model: Some(decision_model.clone()),
        questions,
    };

    let timeout_ms = combo
        .decision_timeout_ms
        .unwrap_or(DEFAULT_DECISION_TIMEOUT_MS);

    let res = execute_system_one_decision(ctx, &decision_model, &sys_req, timeout_ms).await;
    if ctx.req.zdr {
        openproxy_types::zdr::zeroize_json_value(&mut sys_req.state);
    }
    res
}

pub(crate) async fn execute_system_one_decision(
    ctx: &PipelineContext,
    decision_model: &str,
    req: &SystemOneRequest,
    timeout_ms: u64,
) -> Result<Option<openproxy_types::systemone::SystemOneAnswer>, CoreError> {
    let decision_model_owned = decision_model.to_string();
    let (resolved_prov, upstream_model) = ctx
        .pipeline
        .read_db(move |conn| {
            openproxy_db::models::resolve_model_identity(conn, &decision_model_owned)
        })
        .await?;

    let adapters = &ctx.pipeline.config.adapters;
    let adapter = if let Some(ref provider) = resolved_prov {
        adapters.iter().find(|a| a.id() == provider)
    } else {
        adapters
            .iter()
            .find(|a| a.id().as_str() == decision_model)
            .or_else(|| {
                adapters
                    .iter()
                    .find(|a| a.format() == openproxy_types::ProviderFormat::SystemOne)
            })
    }
    .ok_or_else(|| {
        CoreError::Validation(format!(
            "No configured SystemOne adapter for {decision_model}"
        ))
    })?;

    let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
    let timeout_error =
        |_| CoreError::Internal(format!("systemone decision timed out after {timeout_ms}ms"));
    let zdr = ctx.req.zdr;
    if let Some(execute) = adapter.local_system_one_executor() {
        let mut req_clone = req.clone();
        req_clone.model = Some(upstream_model.clone());
        let res = tokio::time::timeout_at(
            deadline,
            tokio::task::spawn_blocking(move || {
                let exec_res = (|| {
                    let response = execute(&req_clone)?;
                    response.validate_answers(&req_clone)?;
                    Ok::<_, CoreError>(response)
                })();
                if zdr {
                    openproxy_types::zdr::zeroize_json_value(&mut req_clone.state);
                }
                exec_res
            }),
        )
        .await
        .map_err(timeout_error)?;

        match res {
            Ok(Ok(mut resp)) => {
                return Ok(req
                    .questions
                    .keys()
                    .next()
                    .and_then(|key| resp.answers.remove(key)));
            }
            Ok(Err(e)) => {
                if zdr {
                    let sanitized = openproxy_types::zdr::zdr_sanitized_error_summary(&e);
                    tracing::warn!(error = %sanitized, "Local decision inference failed, falling back to configured HTTP adapter");
                } else {
                    tracing::warn!(error = %e, "Local decision inference failed, falling back to configured HTTP adapter");
                }
            }
            Err(e) => {
                tracing::warn!(error = %e, "Local decision worker join error, falling back to configured HTTP adapter");
            }
        }
    }

    let url = adapter.build_system_one_url();
    let master_key = std::sync::Arc::clone(&ctx.pipeline.config.master_key);
    let prov_id = adapter.id().clone();
    let api_key = ctx
        .pipeline
        .read_db(move |conn| {
            openproxy_db::accounts::list_api_keys_for_provider(conn, &prov_id, &master_key)
                .map(|keys| keys.into_iter().next().unwrap_or_default())
        })
        .await?;
    let prepared = adapter.prepare_system_one_request(req, &upstream_model)?;
    let headers = crate::zdr_guard::ZdrHeadersGuard::new(
        adapter.build_headers(
            &api_key,
            openproxy_types::TargetFormat::SystemOne,
            &openproxy_types::ModelId::new(upstream_model),
        ),
        zdr,
    );
    let mut upstream_req = UpstreamRequest::post_json(&url, prepared.body);
    upstream_req.allow_loopback = adapter.config().allow_loopback;
    for (key, value) in headers.iter() {
        if let (Ok(name), Ok(value)) = (
            http::header::HeaderName::from_bytes(key.as_bytes()),
            http::header::HeaderValue::from_str(value),
        ) {
            upstream_req.headers.insert(name, value);
        }
    }
    drop(headers);

    let req_body_guard = upstream_req
        .body
        .as_ref()
        .map(|b| crate::zdr_guard::ZdrBytesGuard::new(b.clone(), zdr));
    let cancel = openproxy_adapters::upstream::CancellationToken::new();
    let mut parsed = tokio::time::timeout_at(deadline, async {
        let resp = ctx
            .pipeline
            .config
            .upstream_client
            .call(
                upstream_req,
                openproxy_adapters::upstream::TimeoutProfile::Quota,
                cancel,
            )
            .await
            .map_err(|e| {
                let msg = if zdr {
                    format!(
                        "{url}: {}",
                        crate::zdr_guard::sanitize_upstream_error_kind(&e)
                    )
                } else {
                    format!("{url}: {e:?}")
                };
                CoreError::UpstreamConnection(msg)
            })?;

        if resp.status != 200 {
            return Err(CoreError::Internal(format!(
                "systemone upstream status {}",
                resp.status
            )));
        }
        let body = crate::zdr_guard::ZdrBytesGuard::new(
            resp.body.collect_all_zdr(zdr).await.map_err(|e| {
                let msg = if zdr {
                    format!(
                        "{url}: {}",
                        crate::zdr_guard::sanitize_upstream_error_kind(&e)
                    )
                } else {
                    format!("{url}: {e:?}")
                };
                CoreError::UpstreamConnection(msg)
            })?,
            zdr,
        );
        let json: serde_json::Value = serde_json::from_slice(body.as_bytes())
            .map_err(|e| CoreError::Parse(format!("systemone response: {e}")))?;
        drop(body);
        let json_guard = crate::zdr_guard::ZdrJsonGuard::new(json, zdr);
        let mut parsed: SystemOneResponse =
            adapter.translate_system_one_response(json_guard.take())?;
        prepared.response_context.restore(&mut parsed)?;
        parsed.validate_answers(req)?;
        Ok::<_, CoreError>(parsed)
    })
    .await
    .map_err(timeout_error)??;
    drop(req_body_guard);

    Ok(req
        .questions
        .keys()
        .next()
        .and_then(|key| parsed.answers.remove(key)))
}

#[cfg(test)]
#[path = "../../tests/unit/stages__decision__tests.rs"]
mod tests;
