use crate::{
    ErrorPhase, FailureContext, Pipeline, PipelineRequest, PipelineResult, SingleExecutionParams,
};
use openproxy_types::combos::{Combo, ComboTarget};
use openproxy_types::error::{CoreError, Result};
use openproxy_types::ids::ComboId;
use std::sync::Arc;
use tokio::sync::watch;

/// Whether an error leaves the proxy as a generic class for a combo caller.
///
/// The rule is the HTTP status that was recorded for the attempt, not the
/// internal variant: the same variant answered with `400` or `500` is a
/// different thing for the caller, and two variants with the same status are the
/// same thing. Anything below `400` is not an error response, and `499` means
/// the caller closed the request, so neither is rewritten.
///
/// One family is exempt because this proxy produces it, never a target: the
/// caller's own plan balance and quota windows
/// ([`CoreError::is_caller_quota_rejection`]). Those are its limits and its only
/// actionable information, so they keep their message and `Retry-After`.
pub(crate) fn should_mask_target_error(err: &CoreError, status_code: u16) -> bool {
    // El timeout de watchdog conserva su fase: enmascararlo borraría la
    // información que el executor usa para decidir la rotación.
    !err.is_caller_quota_rejection()
        && !matches!(
            err,
            CoreError::Cancelled(openproxy_types::CancelReason::WatchdogTimeout)
        )
        && status_code >= 400
        && status_code != 499
}

fn flatten_sub_combos(
    repo: &dyn crate::repository::PipelineRepository,
    root_combo_id: ComboId,
    targets: Vec<ComboTarget>,
) -> Result<Vec<ComboTarget>> {
    let mut out = Vec::with_capacity(targets.len());
    let mut visited: Vec<ComboId> = vec![root_combo_id];
    for mut t in targets {
        if let Some(sub_id) = t.sub_combo_id {
            let mut sub_flat = repo.resolve_combo_to_targets(sub_id, &mut visited, 0)?;
            let parent_desc = t.description.take();
            let parent_effort = t.thinking_effort.take();
            for st in &mut sub_flat {
                if let Some(ref desc) = parent_desc
                    && st.description.is_none()
                {
                    st.description = Some(desc.clone());
                }
                if let Some(ref effort) = parent_effort {
                    st.thinking_effort = Some(effort.clone());
                }
            }
            out.extend(sub_flat);
        } else {
            out.push(t);
        }
    }
    repo.expand_account_rotation(out)
}

struct TargetIdCollections {
    model_row_ids: Vec<openproxy_types::ids::ModelRowId>,
    account_ids: Vec<openproxy_types::ids::AccountId>,
    provider_ids_no_account: Vec<openproxy_types::ids::ProviderId>,
}

fn collect_and_dedup_target_ids(eligible: &[ComboTarget]) -> TargetIdCollections {
    let capacity = eligible.len();
    let mut model_row_ids = Vec::with_capacity(capacity);
    let mut account_ids = Vec::with_capacity(capacity);
    let mut provider_ids_no_account = Vec::with_capacity(capacity);

    for t in eligible {
        if let Some(m) = t.model_row_id {
            model_row_ids.push(m);
        }
        if let Some(a) = t.account_id {
            account_ids.push(a);
        } else {
            provider_ids_no_account.push(t.provider_id.clone());
        }
    }

    model_row_ids.sort_unstable_by_key(|id| id.0);
    model_row_ids.dedup_by_key(|id| id.0);
    account_ids.sort_unstable_by_key(|id| id.0);
    account_ids.dedup_by_key(|id| id.0);
    provider_ids_no_account.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    provider_ids_no_account.dedup_by(|a, b| a.0 == b.0);

    TargetIdCollections {
        model_row_ids,
        account_ids,
        provider_ids_no_account,
    }
}

impl Pipeline {
    /// Drive one chat-completion request to completion.
    ///
    /// Prepaid-credit keys pass through the per-key admission gate first: one
    /// request per key is in flight from admission until its debit is
    /// persisted, so concurrent requests cannot all spend the same balance
    /// (see [`crate::credits_gate`]). Keys without ledger rows are untouched.
    pub async fn run(&self, req: PipelineRequest) -> PipelineResult {
        let combo_id = req.combo_id;
        let lane = match self.admit_credit_request(&req).await {
            crate::credits_gate::CreditAdmission::Open(lane) => lane,
            // Boxed to keep the admission enum small; the result is returned
            // whole, so the box is unwrapped rather than cloned.
            crate::credits_gate::CreditAdmission::Denied(result) => return *result,
        };

        let mut result = self.run_stages(req).await;

        if let Some(lane) = lane {
            self.settle_credit_request(lane, &result).await;
        }
        // Last step, after settlement read the real error and after the usage
        // row recorded it: only the response is masked.
        Self::mask_target_error(self.config.error_masking.enabled, combo_id, &mut result);
        result
    }

    /// Hide a failure from a caller routed through a combo.
    ///
    /// The `usage` row, the live log and the trace keep the real cause; only the
    /// response is reduced to a class ([`CoreError::masked_for_client`]). The
    /// one family that keeps its message is the caller's own quota/plan
    /// rejection. A model routed directly (`combo_id` = the synthetic -1) is
    /// left alone too: its caller is the operator debugging a provider.
    pub(crate) fn mask_target_error(enabled: bool, combo_id: ComboId, result: &mut PipelineResult) {
        if !enabled || combo_id.0 <= 0 {
            return;
        }
        let Some(err) = result.error.as_ref() else {
            return;
        };
        if !should_mask_target_error(err, result.status_code) {
            return;
        }
        // The class comes from the recorded status, which is the target's real
        // one; the error variant may have been rebuilt along the way.
        let retry_after_ms = match err {
            CoreError::RateLimited { retry_after_ms, .. } => Some(*retry_after_ms),
            CoreError::MaskedUpstream { retry_after_ms, .. } => *retry_after_ms,
            _ => None,
        };
        // Logged at INFO, not DEBUG: the debug-log ring and journald keep this
        // line, so the operator sees the real cause here and in `usage` while
        // the caller only ever gets the class.
        tracing::info!(
            combo_id = combo_id.0,
            attempts = result.attempts,
            status = result.status_code,
            request_id = result
                .usage_tuple
                .map(|(id, _, _)| id.to_string())
                .unwrap_or_default(),
            original = %err,
            "combo response masked; the real cause stays in this log and in usage"
        );
        let masked = if err.upstream_error_class()
            == Some(openproxy_types::UpstreamErrorClass::MarginNoHealthySellers)
        {
            CoreError::MaskedUpstream {
                status: result.status_code,
                message: "The model is temporarily unavailable. Retry the request.".to_owned(),
                retry_after_ms: None,
            }
        } else {
            CoreError::masked_upstream(result.status_code, retry_after_ms)
        };
        result.error = Some(masked);
    }

    async fn run_stages(&self, req: PipelineRequest) -> PipelineResult {
        use crate::context::PipelineContext;
        use crate::pipeline_chain;
        use crate::stages::{
            executor::UpstreamExecutorStage, quota::QuotaEnforcerStage, router::RouterStage,
            telemetry::TelemetryRecorderStage,
        };

        let ctx = PipelineContext::new(req, self.clone());
        let chain = pipeline_chain![
            TelemetryRecorderStage,
            RouterStage,
            QuotaEnforcerStage,
            UpstreamExecutorStage,
        ];

        match chain.execute(ctx).await {
            Ok(result) => result,
            Err(e) => {
                // Fallback if the chain entirely fails without catching
                Self::failure(e, 1, ErrorPhase::Route)
            }
        }
    }

    pub(crate) async fn flatten_targets(
        &self,
        root_combo_id: &ComboId,
        targets: Vec<ComboTarget>,
    ) -> Result<Vec<ComboTarget>> {
        if !targets.iter().any(|t| t.sub_combo_id.is_some()) {
            return Ok(targets);
        }

        let root_combo_id = *root_combo_id;
        self.async_repo()
            .run(move |repo| flatten_sub_combos(repo, root_combo_id, targets))
            .await
    }
}

fn do_auto_populate(
    repo: &dyn crate::repository::PipelineRepository,
    combo_id: openproxy_types::ids::ComboId,
    combo_name: &str,
) -> Result<usize> {
    if !repo.list_targets(combo_id)?.is_empty() {
        return Ok(0);
    }

    let added = repo.auto_populate_empty_combo(combo_id)?;
    if added > 0 {
        tracing::info!(
            combo_id = combo_id.0,
            combo_name = %combo_name,
            added_targets = added,
            "auto-populated empty combo with healthy provider's active models"
        );
    }
    Ok(added)
}

pub(crate) struct ComboMeta {
    pub(crate) combo: Option<Combo>,
    pub(crate) name: String,
    pub(crate) active_cooldowns:
        Option<std::collections::HashSet<openproxy_types::ids::ComboTargetId>>,
    pub(crate) metadata_error: bool,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct CooldownConfigDefaults {
    pub(crate) cooldown_secs: u64,
    pub(crate) cooldown_max_secs: u64,
    pub(crate) cooldown_factor: u32,
}

pub(crate) fn load_candidate_combos(
    repo: &dyn crate::repository::PipelineRepository,
    eligible: &[ComboTarget],
    providers_map: &std::collections::HashMap<String, String>,
) -> std::collections::HashMap<ComboId, ComboMeta> {
    let mut combo_cache: std::collections::HashMap<ComboId, ComboMeta> =
        std::collections::HashMap::new();

    for t in eligible {
        if t.account_id.is_none() && !crate::credentials::is_anonymous_target(t, providers_map) {
            combo_cache.entry(t.combo_id).or_insert_with(|| {
                let (combo, metadata_error) = match repo.load_combo(t.combo_id) {
                    Ok(c) => (c, false),
                    Err(e) => {
                        tracing::error!(
                            combo_id = t.combo_id.0,
                            error = %e,
                            "failed to load combo metadata during target expansion"
                        );
                        (None, true)
                    }
                };
                let name = match &combo {
                    Some(c) => c.name.clone(),
                    None => format!("combo_{}", t.combo_id.0),
                };
                let active_cooldowns = match repo.get_active_cooldown_targets(t.combo_id) {
                    Ok(set) => Some(set),
                    Err(e) => {
                        tracing::error!(
                            combo_id = t.combo_id.0,
                            error = %e,
                            "failed to load active cooldown targets for combo; skipping cooldown mutation to avoid blind refresh"
                        );
                        None
                    }
                };
                ComboMeta {
                    combo,
                    name,
                    active_cooldowns,
                    metadata_error,
                }
            });
        }
    }
    combo_cache
}

pub(crate) fn record_missing_account_cooldowns(
    repo: &dyn crate::repository::PipelineRepository,
    rejected: Vec<crate::credentials::RejectedTarget>,
    mut combo_cache: std::collections::HashMap<ComboId, ComboMeta>,
    defaults: CooldownConfigDefaults,
) {
    for rej in rejected {
        let Some(meta) = combo_cache.get(&rej.target.combo_id) else {
            continue;
        };

        if meta.metadata_error {
            tracing::warn!(
                combo_id = rej.target.combo_id.0,
                target_id = rej.target.id.0,
                "skipping cooldown recording because combo metadata could not be loaded due to previous database error"
            );
            continue;
        }

        let combo = meta.combo.as_ref();
        let mode = rej.target.cooldown_mode.unwrap_or_else(|| {
            combo.map_or(openproxy_types::config::CooldownMode::Flat, |c| {
                c.cooldown_mode
            })
        });
        let base_secs = rej
            .target
            .cooldown_base_secs
            .or_else(|| combo.and_then(|c| c.cooldown_base_secs))
            .unwrap_or(defaults.cooldown_secs);
        let max_secs = rej
            .target
            .cooldown_max_secs
            .or_else(|| combo.and_then(|c| c.cooldown_max_secs))
            .unwrap_or(defaults.cooldown_max_secs);
        let factor = rej
            .target
            .cooldown_factor
            .or_else(|| combo.and_then(|c| c.cooldown_factor))
            .unwrap_or(defaults.cooldown_factor);

        if mode == openproxy_types::config::CooldownMode::None || base_secs == 0 {
            continue;
        }

        // Check active cooldowns from cache. If active cooldown state could not be determined
        // due to DB error, skip cooldown mutation to avoid blind refresh.
        let Some(active_set) = &meta.active_cooldowns else {
            tracing::warn!(
                combo_id = rej.target.combo_id.0,
                target_id = rej.target.id.0,
                "skipping cooldown recording because active cooldown state could not be determined due to previous database error"
            );
            continue;
        };

        if active_set.contains(&rej.target.id) {
            continue;
        }

        if let Err(e) = repo.record_cooldown(
            rej.target.id,
            &rej.reason,
            mode,
            base_secs,
            max_secs,
            factor,
        ) {
            tracing::error!(
                combo_id = rej.target.combo_id.0,
                combo_name = %rej.combo_name,
                provider = %rej.target.provider_id.as_str(),
                model = %rej.model.model_id.as_str(),
                target_id = rej.target.id.0,
                error = %e,
                "failed to record cooldown for {}: {}",
                rej.reason,
                e
            );
        } else if let Some(set_mut) = combo_cache
            .get_mut(&rej.target.combo_id)
            .and_then(|meta_mut| meta_mut.active_cooldowns.as_mut())
        {
            set_mut.insert(rej.target.id);
        }
    }
}

impl Pipeline {
    pub(crate) async fn auto_populate_if_empty(&self, combo: &Combo) -> Result<usize> {
        let combo_id = combo.id;
        let combo_name = combo.name.clone();
        self.async_repo()
            .run(move |repo| do_auto_populate(repo, combo_id, &combo_name))
            .await
    }

    pub async fn resolve_combo_targets_full(
        &self,
        eligible: Vec<ComboTarget>,
    ) -> Vec<crate::context::ResolvedTarget> {
        if eligible.is_empty() {
            return Vec::new();
        }

        let TargetIdCollections {
            model_row_ids,
            account_ids,
            provider_ids_no_account,
        } = collect_and_dedup_target_ids(&eligible);

        let master_key = Arc::clone(&self.config.master_key);
        let oauth_registry = self.config.oauth_provider_registry.as_ref().map(Arc::clone);
        let defaults = CooldownConfigDefaults {
            cooldown_secs: self.config.cooldown_secs,
            cooldown_max_secs: self.config.cooldown_max_secs,
            cooldown_factor: self.config.cooldown_factor,
        };

        self.async_repo()
            .run(move |repo| {
                let models_map = repo
                    .get_models_by_row_ids(&model_row_ids)
                    .unwrap_or_default();
                let (accounts_map, kiro_map) =
                    repo.get_accounts_meta(&account_ids).unwrap_or_default();
                let providers_map = repo
                    .get_providers_auth_type(&provider_ids_no_account)
                    .unwrap_or_default();
                let id_values: Vec<i64> = account_ids.iter().map(|a| a.0).collect();
                let antigravity_map = repo
                    .get_antigravity_projects(&master_key, &id_values)
                    .unwrap_or_default();

                let combo_cache = load_candidate_combos(repo, &eligible, &providers_map);

                let mut combo_names = std::collections::HashMap::with_capacity(combo_cache.len());
                let mut active_cooldowns_cache =
                    std::collections::HashMap::with_capacity(combo_cache.len());

                for (cid, meta) in &combo_cache {
                    combo_names.insert(*cid, meta.name.clone());
                    if let Some(set) = &meta.active_cooldowns {
                        active_cooldowns_cache.insert(*cid, set.clone());
                    }
                }

                let (resolved, rejected) =
                    crate::credentials::CredentialManager::resolve_credentials_with_rejects(
                        eligible,
                        &crate::credentials::ResolutionMaps {
                            models_map: &models_map,
                            accounts_map: &accounts_map,
                            kiro_map: &kiro_map,
                            antigravity_map: &antigravity_map,
                            providers_map: &providers_map,
                        },
                        master_key.as_ref(),
                        oauth_registry.as_deref(),
                        Some(&combo_names),
                        Some(&active_cooldowns_cache),
                    );

                record_missing_account_cooldowns(repo, rejected, combo_cache, defaults);

                Ok(resolved)
            })
            .await
            .unwrap_or_default()
    }

    /// Execute a test target directly through the full pipeline stages (OAuth refresh, custom adapter,
    /// formatting, wrap_request_body, target headers, dispatcher, retry, translation).
    ///
    /// Admin "test model" traffic is not a bypass: prepaid keys go through the
    /// same admission lane, pre-dispatch budget bound and settlement as a real
    /// chat request.
    pub async fn execute_test_target(
        &self,
        req: PipelineRequest,
        resolved_target: crate::context::ResolvedTarget,
    ) -> PipelineResult {
        let lane = match self.admit_credit_request(&req).await {
            crate::credits_gate::CreditAdmission::Open(lane) => lane,
            crate::credits_gate::CreditAdmission::Denied(result) => return *result,
        };

        let result = self.execute_test_target_inner(req, resolved_target).await;

        if let Some(lane) = lane {
            self.settle_credit_request(lane, &result).await;
        }
        result
    }

    async fn execute_test_target_inner(
        &self,
        req: PipelineRequest,
        resolved_target: crate::context::ResolvedTarget,
    ) -> PipelineResult {
        let dummy_combo = openproxy_types::combos::Combo {
            id: openproxy_types::ids::ComboId(0),
            name: "test_model_combo".to_string(),
            strategy: openproxy_types::combos::Strategy::Priority,
            race_size: 1,
            preventive_rate_limit: false,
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
            decision_model: None,
            decision_timeout_ms: None,
            modality_gate: None,
            sanitize_response: None,
            pricing_schedule: None,
            timeout_overrides: None,
            real_model_id: None,
            purge_reasoning: None,
            pricing_input_per_1m: None,
            pricing_output_per_1m: None,
            pricing_cached_per_1m: None,
        };

        let cancel_tok = openproxy_adapters::upstream::CancellationToken::new();
        self.execute_single(SingleExecutionParams {
            req,
            combo: &dummy_combo,
            resolved_target: &resolved_target,
            attempt: 1,
            race_size: 1,
            total_targets: 1,
            race_cancel: &cancel_tok,
        })
        .await
    }

    pub(crate) async fn execute_single(&self, params: SingleExecutionParams<'_>) -> PipelineResult {
        let SingleExecutionParams {
            req,
            combo,
            resolved_target,
            attempt,
            race_size,
            total_targets,
            race_cancel,
        } = params;
        // SECURITY: every upstream dispatch must carry an api key identity.
        // Keyless executions produce ghost usage rows ("No API Key") and
        // unbillable traffic; callers without a caller identity must resolve
        // one (admin key or the internal tester key) before building the
        // request. See the 2026-11-11 ghost-request incident.
        let Some(_attribution) = req.api_key_id else {
            tracing::error!(
                request_id = %req.request_id,
                "rejected pipeline execution without api key attribution"
            );
            return PipelineResult {
                status_code: 500,
                error: Some(CoreError::Validation(
                    "pipeline request without api key attribution rejected".into(),
                )),
                final_response: None,
                attempts: 1,
                usage_tuple: None,
            };
        };
        let mut ctx = crate::context::PipelineContext::new(req, self.clone());
        ctx.combo = Some(combo.clone());
        ctx.current_target = Some(resolved_target.clone());
        ctx.current_target_attempt = attempt;
        ctx.race_size = race_size;
        ctx.total_targets = total_targets;
        ctx.race_cancel = Some(openproxy_adapters::upstream::CancellationToken::clone(
            race_cancel,
        ));
        ctx.started = Some(std::time::Instant::now());

        if attempt > 1 {
            let mut s = String::with_capacity(48);
            use std::fmt::Write;
            let _ = write!(&mut s, "{}:retry{}", ctx.req.trace_id, attempt - 1);
            ctx.trace_id = s;
        } else {
            ctx.trace_id = ctx.req.trace_id.to_string();
        }

        openproxy_types::emit_stage_event!(
            request_id: ctx.req.request_id,
            trace_id: ctx.trace_id,
            stage: "started",
            elapsed_ms: 0,
            session_hash: crate::session_affinity::SessionAffinityRegistry::extract_session_hash(&ctx.req),
            provider_id: resolved_target.target.provider_id.to_string(),
            upstream_model_id: resolved_target.model.model_id.as_str(),
            timestamp: String::new(),
            endpoint_kind: openproxy_types::endpoint::EndpointKind::Chat,
            api_key_id: ctx.req.api_key_id,
        );
        use crate::pipeline_chain;
        use crate::stages::target::{
            CustomAdapterStage, DispatchStage, FormattingStage, OAuthRefreshStage,
            TimeoutResolutionStage,
        };
        let chain = pipeline_chain![
            OAuthRefreshStage,
            CustomAdapterStage,
            TimeoutResolutionStage,
            FormattingStage,
            DispatchStage,
        ];

        match chain.execute_nested(&mut ctx).await {
            Ok(result) => result,
            Err(e) => {
                // Generic catch-all if a stage returns Err instead of Ok(PipelineResult with error)
                self.record_and_fail_with_trace_id(
                    ctx.req,
                    combo,
                    &resolved_target.target,
                    FailureContext {
                        proxy_url: None,
                        proxy_status: None,
                        attempt,
                        race_size,
                        err: &e,
                        started: ctx.started.unwrap_or_else(std::time::Instant::now),
                        model: Some(&resolved_target.model),
                        connect_ms: None,
                        ttft_ms: None,
                        status_code: e.http_status(),
                    },
                    ctx.trace_id,
                )
                .await
            }
        }
    }

    pub(crate) async fn load_combo(&self, req: &PipelineRequest) -> Result<Combo> {
        if let Some(combo) = req.combo_override.as_ref() {
            return Ok(combo.clone());
        }
        let combo_id = req.combo_id;
        self.async_repo()
            .run(move |repo| {
                repo.load_combo(combo_id)?
                    .ok_or(CoreError::ComboNotFound(combo_id.0))
            })
            .await
    }
}

fn resolve_targets_blocking(
    repo: &dyn crate::repository::PipelineRepository,
    combo: &Combo,
    overrides: Option<Vec<ComboTarget>>,
    rr_counters: &std::sync::Arc<
        dashmap::DashMap<openproxy_types::ids::ComboId, std::sync::atomic::AtomicU64>,
    >,
    selection_registry: &Arc<openproxy_types::SelectionRegistry>,
) -> Result<Vec<ComboTarget>> {
    if let Some(overrides) = overrides {
        let balanced = crate::load_balancing::execute_load_balancing(
            overrides,
            combo,
            rr_counters,
            selection_registry,
        );
        return repo.expand_account_rotation(balanced);
    }

    let _ = repo.list_targets(combo.id)?;
    let ordered = repo.resolve_target_order_with_mode(combo, rr_counters, selection_registry)?;
    repo.expand_account_rotation(ordered)
}

impl Pipeline {
    pub(crate) async fn resolve_targets(
        &self,
        combo: &Combo,
        targets_override: Option<&[ComboTarget]>,
    ) -> Result<Vec<ComboTarget>> {
        let combo_clone = combo.clone();
        let overrides = targets_override.map(<[openproxy_types::ComboTarget]>::to_vec);
        let rr_counters = Arc::clone(&self.rr_counters);
        let selection_registry = Arc::clone(&self.selection_registry);
        self.async_repo()
            .run(move |repo| {
                resolve_targets_blocking(
                    repo,
                    &combo_clone,
                    overrides,
                    &rr_counters,
                    &selection_registry,
                )
            })
            .await
    }

    pub(crate) fn failure(err: CoreError, attempts: u8, _phase: ErrorPhase) -> PipelineResult {
        PipelineResult {
            status_code: err.http_status(),
            error: Some(err),
            final_response: None,
            attempts,
            usage_tuple: None,
        }
    }

    pub(crate) fn client_disconnected_result(
        attempts: u8,
        reason: openproxy_types::CancelReason,
    ) -> PipelineResult {
        Self::failure(CoreError::Cancelled(reason), attempts, ErrorPhase::Retry)
    }

    pub(crate) fn is_client_disconnected(
        rx: &mut watch::Receiver<Option<openproxy_types::CancelReason>>,
    ) -> Option<openproxy_types::CancelReason> {
        crate::dispatcher::fail::is_client_disconnected(rx)
    }

    pub(crate) async fn record_and_fail(
        &self,
        req: PipelineRequest,
        combo: &Combo,
        target: &ComboTarget,
        ctx: FailureContext<'_>,
    ) -> PipelineResult {
        self.dispatcher
            .record_and_fail(req, combo, target, ctx)
            .await
    }

    pub(crate) async fn record_and_fail_with_trace_id(
        &self,
        req: PipelineRequest,
        combo: &Combo,
        target: &ComboTarget,
        ctx: FailureContext<'_>,
        trace_id: String,
    ) -> PipelineResult {
        self.dispatcher
            .record_and_fail_with_trace_id(req, combo, target, ctx, trace_id)
            .await
    }
}

#[cfg(test)]
mod mock_repo;
#[cfg(test)]
mod tests;
