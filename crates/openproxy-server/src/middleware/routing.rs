use std::fmt::Write as _;
use std::sync::Arc;

use axum::{
    extract::{Request, State},
    http::HeaderMap,
    middleware::Next,
    response::Response,
};
use openproxy_core::routing::{self, RoutingPlan, SYNTHETIC_COMBO_ID};
use openproxy_types::combos::{Combo, ComboTarget};
use openproxy_types::{
    CoreError, OpenAIRequest,
    ids::{AccountId, ApiKeyId, ComboId, RequestId},
};
use rusqlite::OptionalExtension as _;

use crate::{
    error::ApiError,
    middleware::auth::{ParsedChatRequest, ValidatedApiToken},
    state::AppState,
};

#[derive(Clone)]
pub struct PreResolvedRoutingPlan {
    pub model: String,
    pub legacy_combo_name: Option<String>,
    pub provider_override: Option<String>,
    pub account_override: Option<AccountId>,
    pub plan: RoutingPlan,
}

impl PreResolvedRoutingPlan {
    pub fn matches_request(
        &self,
        model: &str,
        legacy_combo_name: Option<&str>,
        provider_override: Option<&str>,
        account_override: Option<AccountId>,
    ) -> bool {
        self.model == model
            && self.legacy_combo_name.as_deref() == legacy_combo_name
            && self.provider_override.as_deref() == provider_override
            && self.account_override == account_override
    }
}

#[derive(Clone)]
pub struct ResolvedRoute {
    pub openai_req: Arc<OpenAIRequest>,
    pub combo_id: ComboId,
    pub combo_override: Option<Combo>,
    pub targets_override: Option<Vec<ComboTarget>>,
}

pub async fn routing_middleware(
    State(state): State<AppState>,
    mut req: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let openai_req = req
        .extensions()
        .get::<ParsedChatRequest>()
        .map(|p| Arc::clone(&p.parsed))
        .ok_or_else(|| {
            ApiError(CoreError::Internal(
                "missing ParsedChatRequest in extensions".into(),
            ))
        })?;

    let auth_token = req.extensions().get::<ValidatedApiToken>().cloned();
    let api_key_id = auth_token.as_ref().map(|t| t.key_id);
    let worker_state = state.clone();
    let req_headers = req.headers();
    let (plan, has_key_restrictions) = if let Some(pre) =
        req.extensions().get::<PreResolvedRoutingPlan>()
        && pre.matches_request(
            &openai_req.model,
            req_headers
                .get("x-openproxy-combo")
                .and_then(|v| v.to_str().ok()),
            req_headers
                .get("x-openproxy-provider")
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty()),
            req_headers
                .get("x-openproxy-account")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.trim().parse::<i64>().ok())
                .map(AccountId),
        ) {
        let mut plan = pre.plan.clone();
        match auth_token.as_ref() {
            Some(auth) => {
                let has_restrictions = auth_has_routing_restrictions(auth);
                let plan_is_combo = matches!(plan, RoutingPlan::Combo { .. });

                // Fast path pure in-memory: if no SQL filtering is required,
                // apply combo check in Tokio without spawning a blocking thread.
                if !has_restrictions || !plan_is_combo {
                    let has_restr =
                        apply_auth_restrictions_to_plan(&worker_state, &mut plan, auth)?;
                    (plan, has_restr)
                } else {
                    let auth = auth.clone();
                    crate::error::run_blocking(move || {
                        let has_restr =
                            apply_auth_restrictions_to_plan(&worker_state, &mut plan, &auth)?;
                        Ok((plan, has_restr))
                    })
                    .await?
                }
            }
            None => (plan, false),
        }
    } else {
        let headers = req.headers().clone();
        let request = Arc::clone(&openai_req);
        crate::error::run_blocking(move || {
            resolve_routing_plan(&worker_state, &headers, &request, auth_token.as_ref())
        })
        .await?
    };
    let (combo_id, combo_override, targets_override) =
        translate_plan_to_targets(&state, plan, has_key_restrictions, api_key_id).await?;

    let resolved = ResolvedRoute {
        openai_req,
        combo_id,
        combo_override,
        targets_override,
    };

    req.extensions_mut().insert(resolved);

    Ok(next.run(req).await)
}

fn resolve_raw_routing_plan(
    state: &AppState,
    legacy_combo_name: Option<&str>,
    provider_override: Option<&str>,
    account_override: Option<AccountId>,
    model: &str,
) -> Result<RoutingPlan, ApiError> {
    let r = state.db_pool().reader();
    if let Some(name) = legacy_combo_name {
        match openproxy_db::combos::get_combo_by_name(&r, name)? {
            Some(combo) => {
                let mut targets = openproxy_db::combos::list_targets(&r, combo.id)?;
                if let Some(aid) = account_override {
                    let prov_row: Option<String> = r
                        .query_row(
                            "SELECT provider_id FROM accounts WHERE id = ?1",
                            rusqlite::params![aid.0],
                            |row| row.get(0),
                        )
                        .optional()
                        .ok()
                        .flatten();
                    if let Some(prov) = prov_row {
                        for t in &mut targets {
                            if t.provider_id.as_str() == prov {
                                t.account_id = Some(aid);
                            }
                        }
                        targets
                            .retain(|t| t.provider_id.as_str() == prov || t.sub_combo_id.is_some());
                    }
                }
                Ok(RoutingPlan::Combo {
                    combo_id: combo.id,
                    combo_name: combo.name,
                    strategy: combo.strategy,
                    race_size: combo.race_size,
                    targets,
                })
            }
            None => Err(ApiError(CoreError::ComboNotFound(0))),
        }
    } else {
        // Snapshot fast path: hash lookups against the in-memory routing
        // snapshot (PRAGMA data_version invalidation). Falls back to the
        // SQL path only when the snapshot itself can't be built.
        match routing::snapshot::resolve_with_options_snap(
            state.db_pool(),
            model,
            provider_override,
            account_override,
        ) {
            Ok(plan) => Ok(plan),
            Err(_) => Ok(routing::resolve_with_options(
                &r,
                model,
                provider_override,
                account_override,
            )?),
        }
    }
}

fn filter_combo_targets_by_auth(
    state: &AppState,
    combo_id: openproxy_types::ComboId,
    targets: &mut Vec<ComboTarget>,
    auth: &ValidatedApiToken,
) -> Result<(), ApiError> {
    let is_whitelisted_combo = auth
        .key
        .allowed_combos
        .as_deref()
        .is_some_and(|ac| !ac.is_empty() && ac.contains(&combo_id.0));

    let r = state.db_pool().reader();
    if !is_whitelisted_combo {
        targets.retain(|target| {
            target
                .sub_combo_id
                .is_none_or(|sub_id| auth.is_combo_allowed(sub_id.0))
        });
        *targets = openproxy_core::routing::flatten_targets(&r, std::mem::take(targets))
            .map_err(ApiError)?;
    }
    targets.retain(|target| {
        // `allowed_models` is additive and overrides BOTH the model and the
        // provider blacklists (see `ApiKey::is_model_allowed`), so the provider
        // blacklist must not gate here before that allowlist has been
        // consulted — doing so silently blocked explicitly-opened models
        // whenever they arrived through a combo instead of a direct call.
        let model_allowed = target
            .model_row_id
            .and_then(|row_id| {
                openproxy_core::models::get_by_row_id(&r, row_id)
                    .ok()
                    .flatten()
            })
            .map(|m| auth.is_model_allowed(m.model_id.as_str(), Some(target.provider_id.as_str())));

        let prov_blacklisted = auth.key.blacklisted_providers.as_deref().is_some_and(|bp| {
            bp.iter()
                .any(|p| p == target.provider_id.as_str() || p == "*")
        });

        // If the combo itself was explicitly whitelisted on this key, its member targets
        // are allowed to route to their respective providers even if allowed_providers
        // restricts direct model calls — EXCEPT `blacklisted_providers`, which remains
        // an absolute deny.
        if is_whitelisted_combo {
            return !prov_blacklisted;
        }

        match model_allowed {
            Some(allowed) => allowed,
            // No resolvable model row: the allowlist cannot be evaluated, so
            // fall back to the provider rules and still honour the blacklist.
            None => !prov_blacklisted && auth.is_provider_allowed(target.provider_id.as_str()),
        }
    });

    if targets.is_empty() {
        return Err(ApiError(CoreError::Auth(
            "all upstream targets in combo are restricted for this key".to_string(),
        )));
    }
    Ok(())
}

fn auth_has_routing_restrictions(auth: &ValidatedApiToken) -> bool {
    auth.key.only_whitelisted
        || auth.key.blacklisted_providers.is_some()
        || auth.key.allowed_providers.is_some()
        || auth.key.blacklisted_models.is_some()
        || auth
            .key
            .allowed_models
            .as_ref()
            .is_some_and(|a| !a.is_empty())
        || auth
            .key
            .allowed_combos
            .as_ref()
            .is_some_and(|c| !c.is_empty())
}

fn apply_auth_restrictions_to_plan(
    state: &AppState,
    plan: &mut RoutingPlan,
    auth: &ValidatedApiToken,
) -> Result<bool, ApiError> {
    let RoutingPlan::Combo {
        combo_id, targets, ..
    } = plan
    else {
        return Ok(false);
    };

    if combo_id.0 != openproxy_core::routing::SYNTHETIC_COMBO_ID
        && !auth.is_combo_allowed(combo_id.0)
    {
        return Err(ApiError(CoreError::Auth(
            "combo not allowed for this key".to_string(),
        )));
    }

    let has_restrictions = auth_has_routing_restrictions(auth);
    if has_restrictions {
        filter_combo_targets_by_auth(state, *combo_id, targets, auth)?;
    }

    Ok(has_restrictions)
}

fn resolve_routing_plan(
    state: &AppState,
    headers: &HeaderMap,
    openai_req: &OpenAIRequest,
    auth_result: Option<&ValidatedApiToken>,
) -> Result<(RoutingPlan, bool), ApiError> {
    let legacy_combo_name = headers
        .get("x-openproxy-combo")
        .and_then(|v| v.to_str().ok());
    let provider_override = headers
        .get("x-openproxy-provider")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let account_override = headers
        .get("x-openproxy-account")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<i64>().ok())
        .map(AccountId);

    let mut plan = resolve_raw_routing_plan(
        state,
        legacy_combo_name,
        provider_override,
        account_override,
        &openai_req.model,
    )?;
    let has_restrictions = match auth_result {
        Some(auth) => apply_auth_restrictions_to_plan(state, &mut plan, auth)?,
        None => false,
    };

    Ok((plan, has_restrictions))
}

pub type RoutingPlanTargets = (
    ComboId,
    Option<openproxy_types::Combo>,
    Option<Vec<openproxy_types::ComboTarget>>,
);

async fn translate_plan_to_targets(
    state: &AppState,
    plan: RoutingPlan,
    has_key_restrictions: bool,
    api_key_id: Option<ApiKeyId>,
) -> Result<RoutingPlanTargets, ApiError> {
    match plan {
        RoutingPlan::Combo {
            combo_id,
            combo_name,
            strategy,
            race_size,
            targets,
        } => {
            if combo_id.0 == SYNTHETIC_COMBO_ID {
                let synthetic_combo = openproxy_types::combos::Combo {
                    id: combo_id,
                    name: combo_name,
                    strategy,
                    race_size,
                    created_at: String::new(),
                    context_window: None,
                    max_output_tokens: None,
                    priority_mode: openproxy_types::combos::PriorityMode::Strict,
                    cooldown_mode: openproxy_types::config::CooldownMode::Flat,
                    cooldown_base_secs: None,
                    cooldown_max_secs: None,
                    cooldown_factor: None,
                    lkgp_exploration_rate: None,
                    selection_window_secs: None,
                    preventive_rate_limit: false,
                    decision_model: None,
                    decision_timeout_ms: None,
                    modality_gate: None,
                    sanitize_response: None,
                    real_model_id: None,
                    purge_reasoning: None,
                    pricing_input_per_1m: None,
                    pricing_output_per_1m: None,
                    pricing_cached_per_1m: None,
            pricing_discount_pct: 0.0,
                    pricing_schedule: None,
                    timeout_overrides: None,
                };
                Ok((combo_id, Some(synthetic_combo), Some(targets)))
            } else if has_key_restrictions {
                Ok((combo_id, None, Some(targets)))
            } else {
                Ok((combo_id, None, None))
            }
        }
        RoutingPlan::NotFound { model, hint } => {
            record_model_not_found_usage_row(state, RequestId::new(), api_key_id, &model).await;
            // `ModelNotFound`'s Display already renders the "model not found:"
            // prefix — passing a prefixed string duplicated the phrase.
            let mut model_field = model.clone();
            if let Some(h) = hint {
                let _ = write!(model_field, " (hint: {h})");
            }
            Err(ApiError(CoreError::model_not_found(
                "<unknown>",
                model_field,
            )))
        }
    }
}

async fn record_model_not_found_usage_row(
    state: &AppState,
    request_id: RequestId,
    api_key_id: Option<ApiKeyId>,
    upstream_model: &str,
) {
    use openproxy_types::ids::{ProviderId, TraceId};
    use openproxy_types::{USAGE_FLAG_CLIENT_RESPONSE, UsageInput};
    let input = UsageInput {
        proxy_url: None,
        proxy_status: None,
        request_id,
        trace_id: TraceId::new().to_string(),
        attempt: 1,
        provider_id: ProviderId::new(""),
        account_id: None,
        combo_id: None,
        combo_target_id: None,
        model_row_id: None,
        upstream_model_id: upstream_model.to_string(),
        prompt_tokens: None,
        completion_tokens: None,
        cached_tokens: None,
        connect_ms: None,
        ttft_ms: None,
        total_ms: 0,
        status_code: 404,
        error_msg: Some("model_not_found".to_string()),
        race_total: 1,
        api_key_id,
        request_body_json: None,
        response_body_json: None,
        request_headers: None,
        response_headers: None,
        error_message: Some("model_not_found".to_string()),
        race_attempts: 1,
        stop_reason: None,
        compression_savings_pct: None,
        compression_techniques: None,
        pii_redacted: None,
        endpoint_kind: openproxy_types::EndpointKind::Chat,
        flags: USAGE_FLAG_CLIENT_RESPONSE,
        audio_ms: None,
        session_hash: None,
        max_chunk_gap_ms: None,
        avg_chunk_gap_ms: None,
    };
    if let Err(error) = state
        .enqueue_usage(openproxy_pipeline::worker::BackgroundJob::RecordUsage(
            Box::new(input),
        ))
        .await
    {
        tracing::error!(%error, "failed to enqueue model_not_found usage");
    }
}

#[cfg(test)]
#[path = "../../tests/unit/middleware__routing_reuse_tests.rs"]
mod routing_reuse_tests;
