use crate::{error::ApiError, state::AppState};
use axum::{extract::State, http::HeaderMap};
// The plan-quota window system only exists with payments.
#[cfg(feature = "payments")]
use openproxy_core::api_key_quotas;
use openproxy_core::api_keys::{self as core_api_keys, ApiKey};
use openproxy_types::{CoreError, ids::ApiKeyId};
use std::sync::Arc;

use super::auth_sanitization::{
    inject_deepseek_reasoning_if_needed, read_request_body_capped, sanitize_tool_calls,
};
pub(crate) use super::auth_sanitization::{
    normalize_responses_tools, translate_responses_to_openai,
};

/// Extracted parsed JSON payload for the chat endpoint.
#[derive(Clone)]
pub struct ParsedChatRequest {
    pub parsed: Arc<openproxy_types::OpenAIRequest>,
    pub bytes: bytes::Bytes,
    pub zdr: bool,
}

impl ParsedChatRequest {
    /// Take ownership of the raw request bytes without leaving a duplicate handle.
    pub fn take_bytes(&mut self) -> bytes::Bytes {
        std::mem::take(&mut self.bytes)
    }
}

impl Drop for ParsedChatRequest {
    fn drop(&mut self) {
        if self.zdr {
            let prev = std::mem::replace(
                &mut self.parsed,
                Arc::new(openproxy_types::OpenAIRequest::default()),
            );
            if let Some(mut owned) = Arc::into_inner(prev) {
                openproxy_types::zdr::zeroize_openai_request(&mut owned);
            }
            openproxy_types::zdr::zeroize_bytes_if_unique(&mut self.bytes);
        }
    }
}

struct ZdrOpenAIRequestGuard {
    req: openproxy_types::OpenAIRequest,
    zdr: bool,
}

impl ZdrOpenAIRequestGuard {
    fn new(req: openproxy_types::OpenAIRequest, zdr: bool) -> Self {
        Self { req, zdr }
    }

    fn into_inner(mut self) -> openproxy_types::OpenAIRequest {
        self.zdr = false;
        std::mem::take(&mut self.req)
    }
}

impl Drop for ZdrOpenAIRequestGuard {
    fn drop(&mut self) {
        if self.zdr {
            openproxy_types::zdr::zeroize_openai_request(&mut self.req);
        }
    }
}

/// Result of a successful chat authentication — the key id plus any
/// per-key restrictions that need to be enforced after routing.
#[derive(Clone, Debug)]
pub struct ValidatedApiToken {
    pub key: Arc<core_api_keys::ApiKey>,
    pub key_id: ApiKeyId,
}

impl ValidatedApiToken {
    pub fn is_combo_allowed(&self, combo_id: i64) -> bool {
        self.key.is_combo_allowed(combo_id)
    }

    pub fn is_provider_allowed(&self, provider_id: &str) -> bool {
        self.key.is_provider_allowed(provider_id)
    }

    pub fn is_model_allowed(&self, model: &str, provider_id: Option<&str>) -> bool {
        self.key.is_model_allowed(model, provider_id)
    }

    pub fn is_zdr(&self) -> bool {
        self.key.zdr
    }
}

pub(crate) fn extract_bearer_or_api_key_token(headers: &HeaderMap) -> Option<&str> {
    headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "))
        .map(str::trim)
        .or_else(|| {
            headers
                .get("x-api-key")
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
        })
        .filter(|t| !t.is_empty())
}

/// Resolve the caller from the `Authorization` header.
/// Reject the request with 429 when the key already spent its dollar cap in
/// any enabled quota window. Keys without a quota row pass untouched.
///
/// The fixed 5h window opens lazily with the key's first request: when the
/// check reports a missing/expired anchor, the request re-anchors the window
/// (a conditional write that only fires on expiry) and checks again — the
/// fresh window starts at zero.
///
/// Payments-disabled build: no quota tables exist, so no key can ever have a
/// cap and the check no-ops.
/// Check both plan-quota caps (when `payments` is enabled) and prepaid credit
/// balance in a single `spawn_read` round-trip.
async fn enforce_key_quota_and_balance(state: &AppState, key_id: ApiKeyId) -> Result<(), ApiError> {
    #[cfg(feature = "payments")]
    let (mut quota_outcome, balance_outcome) = state
        .db_pool()
        .spawn_read(move |r| {
            let quota = api_key_quotas::check(r, key_id)?;
            let balance = if openproxy_db::credits_ledger::is_credit_based(r, key_id.0)? {
                Some(openproxy_db::credits_ledger::spendable_balance_units(r, key_id.0)?)
            } else {
                None
            };
            Ok((quota, balance))
        })
        .await
        .map_err(|e| {
            tracing::error!(%e, "db error checking api key quota and credit balance");
            ApiError(CoreError::Internal("quota/balance check failed".into()))
        })?;

    #[cfg(feature = "payments")]
    {
        if matches!(quota_outcome, api_key_quotas::QuotaCheck::ReanchorNeeded) {
            state
                .db_pool()
                .spawn_write(move |w| api_key_quotas::anchor_five_hour_window(w, key_id))
                .await
                .map_err(|e| {
                    tracing::error!(%e, "db error anchoring the 5h quota window");
                    ApiError(CoreError::Internal("quota window anchor failed".into()))
                })?;
            quota_outcome = state
                .db_pool()
                .spawn_read(move |r| api_key_quotas::check(r, key_id))
                .await
                .map_err(|e| {
                    tracing::error!(%e, "db error re-checking api key quota");
                    ApiError(CoreError::Internal("quota check failed".into()))
                })?;
        }
        if let api_key_quotas::QuotaCheck::Violated(violation) = quota_outcome {
            tracing::warn!(
                key_id = key_id.0,
                window = violation.window,
                spent = violation.spent_usd,
                cap = violation.cap_usd,
                "api key quota exceeded"
            );
            return Err(ApiError(CoreError::QuotaExceeded {
                window: violation.window.to_string(),
                spent_usd: violation.spent_usd,
                cap_usd: violation.cap_usd,
                resets_at: violation
                    .resets_at
                    .unwrap_or_else(|| "unknown reset".into()),
            }));
        }
    }

    #[cfg(not(feature = "payments"))]
    let balance_outcome = state
        .db_pool()
        .spawn_read(move |r| {
            if !openproxy_db::credits_ledger::is_credit_based(r, key_id.0)? {
                return Ok(None);
            }
            openproxy_db::credits_ledger::balance_units(r, key_id.0).map(Some)
        })
        .await
        .map_err(|e| {
            tracing::error!(%e, "db error checking credit balance");
            ApiError(CoreError::Internal("credit balance check failed".into()))
        })?;

    if let Some(balance_units) = balance_outcome
        && balance_units <= 0
    {
        tracing::warn!(key_id = key_id.0, "credit balance exhausted");
        return Err(ApiError(CoreError::InsufficientCredits {
            balance_usd: 0.0,
        }));
    }
    Ok(())
}

pub(crate) async fn authenticate(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<Option<ValidatedApiToken>, ApiError> {
    static ALLOW_ANONYMOUS_DEPRECATION: std::sync::Once = std::sync::Once::new();
    if state.config().server.allow_anonymous {
        ALLOW_ANONYMOUS_DEPRECATION.call_once(|| {
            tracing::warn!(
                "server.allow_anonymous is deprecated and ignored: every /v1 request requires an api key"
            );
        });
    }
    let Some(token) = extract_bearer_or_api_key_token(headers) else {
        return Err(ApiError(CoreError::Auth("missing api key".into())));
    };

    let key = match verify_key_credentials(state, token, "chat").await {
        Ok(k) => k,
        Err(e) => {
            if let Ok(admin_key) = verify_key_credentials(state, token, "manage").await {
                admin_key
            } else {
                return Err(e);
            }
        }
    };

    if key.scopes.iter().any(|s| s == "manage")
        && let Some(target_key_id) = headers
            .get("x-openproxy-api-key-id")
            .or_else(|| headers.get("x-openproxy-key-id"))
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<i64>().ok())
    {
        let target_key = state
            .db_pool()
            .spawn_read(move |r| core_api_keys::get_by_id(r, ApiKeyId(target_key_id)))
            .await
            .map_err(|e| {
                tracing::error!(%e, "db error looking up simulated api key");
                ApiError(CoreError::Auth("invalid simulated api key".into()))
            })?
            .ok_or_else(|| {
                ApiError(CoreError::Auth(format!(
                    "api key id #{target_key_id} not found"
                )))
            })?;

        validate_key_record(&target_key, "chat")?;

        let token = ValidatedApiToken {
            key_id: target_key.id,
            key: Arc::new(target_key),
        };
        enforce_key_quota_and_balance(state, token.key_id).await?;
        return Ok(Some(token));
    }

    let token = ValidatedApiToken {
        key_id: key.id,
        key,
    };
    enforce_key_quota_and_balance(state, token.key_id).await?;
    Ok(Some(token))
}

pub(crate) fn validate_key_record_any_scope(
    key: &ApiKey,
    allowed_scopes: &[&str],
) -> Result<(), ApiError> {
    if !key.is_active {
        return Err(ApiError(CoreError::Auth(
            "api key revoked or inactive".into(),
        )));
    }

    if let Some(exp) = &key.expires_at
        && core_api_keys::is_expired(Some(exp), chrono::Utc::now())
            .map_err(|e| ApiError(CoreError::Internal(format!("expires_at check: {e}"))))?
    {
        return Err(ApiError(CoreError::Auth("api key expired".into())));
    }

    if !allowed_scopes.is_empty()
        && !key
            .scopes
            .iter()
            .any(|s| allowed_scopes.contains(&s.as_str()))
    {
        return Err(ApiError(CoreError::Auth(
            "api key lacks required scope".into(),
        )));
    }
    Ok(())
}

pub(crate) fn validate_key_record(key: &ApiKey, required_scope: &str) -> Result<(), ApiError> {
    validate_key_record_any_scope(key, &[required_scope])
}

pub(crate) fn is_cached_key_valid_for_scope(
    state: &AppState,
    token: &str,
    required_scope: &str,
) -> bool {
    let key_hash = core_api_keys::hash_key(token);
    state
        .get_cached_api_key(&key_hash)
        .is_some_and(|key| validate_key_record(&key, required_scope).is_ok())
}

/// Validate an API key credential against active keys for any of the given scopes
pub(crate) async fn verify_key_credentials_any_scope(
    state: &AppState,
    token: &str,
    allowed_scopes: &[&str],
) -> Result<Arc<core_api_keys::ApiKey>, ApiError> {
    let key_hash = core_api_keys::hash_key(token);
    let cache_epoch = state.api_key_cache_epoch();
    let (key, was_cached) = if let Some(cached) = state.get_cached_api_key(&key_hash) {
        (cached, true)
    } else {
        let lookup_hash = key_hash.clone();
        let fetched = state
            .db_pool()
            .spawn_read(move |r| core_api_keys::get_by_hash(r, &lookup_hash))
            .await
            .map_err(|e| {
                tracing::error!(%e, "db error looking up api key");
                ApiError(CoreError::Auth("invalid api key".into()))
            })?
            .ok_or_else(|| ApiError(CoreError::Auth("invalid api key".into())))?;
        (Arc::new(fetched), false)
    };

    validate_key_record_any_scope(&key, allowed_scopes)?;
    if !was_cached {
        state.cache_api_key_if_epoch(Arc::clone(&key), cache_epoch);
    }

    // Security (OP-15): `touch_last_used` is throttled in SQL to one write per
    // LAST_USED_THROTTLE_SECS, but the old code contended for the pool's
    // SINGLE writer mutex on every authenticated request — at high RPS a
    // single key monopolized the writer and delayed usage tracking and admin
    // operations. The fetched row already tells us whether a stamp is due, so
    // only take the writer when it actually is.
    if last_used_needs_stamp(key.last_used_at.as_ref()) {
        let key_id = key.id;
        if let Err(e) = state.touch_last_used_batched(key_id).await {
            tracing::warn!(%e, "failed to touch last_used_at for api key");
        }
        // Refresh the cached stamp so the next request does not re-contend for
        // another LAST_USED_THROTTLE_SECS window (the cache holds an Arc, so
        // the row is cloned with the new stamp).
        let mut refreshed = (*key).clone();
        refreshed.last_used_at = Some(chrono::Utc::now().format("%Y-%m-%d %H:%M:%S").to_string());
        state.cache_api_key_if_epoch(Arc::new(refreshed), cache_epoch);
    }

    Ok(key)
}

/// Validate an API key credential against active keys
pub(crate) async fn verify_key_credentials(
    state: &AppState,
    token: &str,
    required_scope: &str,
) -> Result<Arc<core_api_keys::ApiKey>, ApiError> {
    verify_key_credentials_any_scope(state, token, &[required_scope]).await
}

/// `true` when the row's `last_used_at` is older than the DB-side throttle
/// window (or missing/unparseable, which errs on the side of stamping).
fn last_used_needs_stamp(last_used_at: Option<&String>) -> bool {
    let Some(stamp) = last_used_at else {
        return true;
    };
    match chrono::NaiveDateTime::parse_from_str(stamp, "%Y-%m-%d %H:%M:%S") {
        Ok(stamp) => {
            (chrono::Utc::now().naive_utc() - stamp).num_seconds()
                > core_api_keys::LAST_USED_THROTTLE_SECS
        }
        Err(_) => true,
    }
}

async fn verify_combo_authorization(
    state: &AppState,
    auth: Option<&ValidatedApiToken>,
    model_name: &str,
    allow_shadowed_combo: bool,
) -> Result<Option<openproxy_core::routing::RoutingPlan>, ApiError> {
    let requested = model_name.to_owned();
    let model_name = model_name.to_owned();
    let pool = Arc::clone(state.db_pool());
    let plan = tokio::task::spawn_blocking(move || {
        openproxy_core::routing::snapshot::resolve_with_options_snap(&pool, &model_name, None, None)
            .or_else(|_| {
                let r = pool.reader();
                openproxy_core::routing::resolve(&r, &model_name)
            })
            .ok()
    })
    .await
    .ok()
    .flatten();

    if let Some(openproxy_core::routing::RoutingPlan::Combo { combo_id, .. }) = &plan
        && combo_id.0 != openproxy_core::routing::SYNTHETIC_COMBO_ID
        && let Some(auth) = auth
        && !auth.is_combo_allowed(combo_id.0)
    {
        return Err(ApiError(CoreError::Auth(
            "combo not allowed for this key".into(),
        )));
    }

    // Bare names resolve combo-first now (see routing::resolve_with_options):
    // a bare name always lands on the same-named combo when one exists, and
    // never on a provider's model row. A key denied that combo but allowed a
    // colliding model can still reach the model through its explicit
    // `provider/model` prefix instead of a 401.
    if allow_shadowed_combo && let Some(auth) = auth {
        let resolved_as_real_combo = matches!(
            &plan,
            Some(openproxy_core::routing::RoutingPlan::Combo { combo_id, .. })
                if combo_id.0 != openproxy_core::routing::SYNTHETIC_COMBO_ID
        );
        if !resolved_as_real_combo && !auth.is_model_allowed(&requested, None) {
            let combo_key = format!("combo:{requested}");
            let pool = Arc::clone(state.db_pool());
            let combo_plan = tokio::task::spawn_blocking(move || {
                openproxy_core::routing::snapshot::resolve_with_options_snap(
                    &pool, &combo_key, None, None,
                )
                .or_else(|_| {
                    let r = pool.reader();
                    openproxy_core::routing::resolve(&r, &combo_key)
                })
                .ok()
            })
            .await
            .ok()
            .flatten();
            if let Some(openproxy_core::routing::RoutingPlan::Combo { combo_id, .. }) = &combo_plan
                && combo_id.0 != openproxy_core::routing::SYNTHETIC_COMBO_ID
                && auth.is_combo_allowed(combo_id.0)
            {
                return Ok(combo_plan);
            }
        }
    }
    Ok(plan)
}

/// Authenticate the request against active API keys and verify model/combo authorization,
/// returning both the key ID and whether Zero Data Retention (ZDR) is enabled for the key.
pub(crate) async fn authenticate_and_authorize_model_with_zdr(
    state: &AppState,
    headers: &HeaderMap,
    model_name: &str,
) -> Result<(Option<ApiKeyId>, bool), ApiError> {
    let auth_result = authenticate(state, headers).await?;

    // These endpoints dispatch the model string themselves, so a combo that
    // shadows a model row cannot be honoured here: authorizing the combo would
    // route the caller to a model its key is not allowed. Only the chat path,
    // which dispatches the resolved plan, opts into the shadowed-combo swap.
    let combo_plan =
        verify_combo_authorization(state, auth_result.as_ref(), model_name, false).await?;
    // A combo that passed the key's combo allowlist (`is_combo_allowed`) is
    // authorized as a combo: the model-name gate does not apply to it. A
    // combo name will generally not match the plan's model allowlist even
    // when the combo itself is explicitly allowed.
    let combo_allowed = matches!(
        combo_plan,
        Some(openproxy_core::routing::RoutingPlan::Combo { combo_id, .. })
            if combo_id.0 != openproxy_core::routing::SYNTHETIC_COMBO_ID
    );

    if let Some(token) = &auth_result
        && !combo_allowed
        && !token.is_model_allowed(model_name, None)
    {
        return Err(ApiError(CoreError::Auth(format!(
            "model '{model_name}' not allowed or blacklisted for this key"
        ))));
    }

    let is_zdr = auth_result.as_ref().is_some_and(|r| r.key.zdr);
    Ok((auth_result.as_ref().map(|r| r.key_id), is_zdr))
}

pub async fn auth_middleware(
    State(state): State<AppState>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Result<axum::response::Response, crate::error::ApiError> {
    let (mut parts, body) = req.into_parts();
    let path = parts.uri.path();
    let is_responses = path == "/v1/responses"
        || path == "/responses"
        || path.starts_with("/v1/responses?")
        || path.starts_with("/responses?")
        || path.ends_with("/responses");
    let is_messages = path == "/v1/messages" || path == "/messages" || path.ends_with("/messages");

    let auth_result = authenticate(&state, &parts.headers).await?;
    let is_zdr = auth_result.as_ref().is_some_and(|t| t.key.zdr);

    // Security (OP-14): use the configured request body limit instead of a
    // hardcoded 32 MiB that ignored `server.request_max_body_bytes`.
    let mut bytes =
        match read_request_body_capped(body, state.config().server.request_max_body_bytes).await {
            Ok(b) => b,
            Err(resp) => return Ok(*resp),
        };

    let parsed: openproxy_types::OpenAIRequest = if is_responses {
        let mut responses_req: openproxy_types::ResponsesRequest =
            match serde_json::from_slice(&bytes) {
                Ok(r) => r,
                Err(e) => {
                    if is_zdr {
                        openproxy_types::zdr::zeroize_bytes_if_unique(&mut bytes);
                    }
                    return Err(crate::error::client_body_parse_error(
                        "Invalid Responses request",
                        &e,
                    ));
                }
            };
        if responses_req.model.trim().is_empty() {
            if is_zdr {
                openproxy_types::zdr::zeroize_responses_request(&mut responses_req);
                openproxy_types::zdr::zeroize_bytes_if_unique(&mut bytes);
            }
            return Err(ApiError(CoreError::Validation("model is required".into())));
        }
        let translated = translate_responses_to_openai(&responses_req);
        if is_zdr {
            openproxy_types::zdr::zeroize_responses_request(&mut responses_req);
        }
        translated
    } else if is_messages {
        let anthropic_req: openproxy_pipeline::translation::AnthropicRequest =
            match serde_json::from_slice(&bytes) {
                Ok(r) => r,
                Err(e) => {
                    if is_zdr {
                        openproxy_types::zdr::zeroize_bytes_if_unique(&mut bytes);
                    }
                    return Err(crate::error::client_body_parse_error(
                        "Invalid Anthropic request",
                        &e,
                    ));
                }
            };
        openproxy_pipeline::translation::anthropic_request_to_openai(anthropic_req)
    } else {
        let mut req: openproxy_types::OpenAIRequest = match serde_json::from_slice(&bytes) {
            Ok(r) => r,
            Err(e) => {
                if is_zdr {
                    openproxy_types::zdr::zeroize_bytes_if_unique(&mut bytes);
                }
                return Err(crate::error::client_body_parse_error(
                    "Invalid request body",
                    &e,
                ));
            }
        };

        if req.messages.is_empty()
            && let Some(mut input_val) = req.extra.remove("input")
        {
            let parsed_items =
                <Vec<openproxy_types::ResponsesInputItem> as serde::Deserialize>::deserialize(
                    &input_val,
                )
                .ok()
                .or_else(|| {
                    input_val.as_str().map(|s| {
                        vec![openproxy_types::ResponsesInputItem::Message {
                            role: "user".to_string(),
                            content: openproxy_types::ResponsesContent::Plain(s.to_owned()),
                        }]
                    })
                });
            if is_zdr {
                openproxy_types::zdr::zeroize_json_value(&mut input_val);
            }
            if let Some(input_items) = parsed_items {
                let max_output = req
                    .extra
                    .remove("max_output_tokens")
                    .and_then(|v| v.as_u64())
                    .map(|v| v as u32);
                let mut synthetic_req = openproxy_types::ResponsesRequest {
                    model: req.model.clone(),
                    instructions: None,
                    input: input_items,
                    tools: req.tools.clone(),
                    tool_choice: req.tool_choice.clone(),
                    stream: req.stream,
                    max_output_tokens: max_output,
                    temperature: req.temperature,
                    top_p: req.top_p,
                    previous_response_id: None,
                    extra: req.extra.clone(),
                };
                let translated = translate_responses_to_openai(&synthetic_req);
                if is_zdr {
                    openproxy_types::zdr::zeroize_responses_request(&mut synthetic_req);
                    openproxy_types::zdr::zeroize_openai_request(&mut req);
                }
                req = translated;
            }
        }
        req.tools = normalize_responses_tools(req.tools);
        req
    };

    let mut parsed = ZdrOpenAIRequestGuard::new(parsed, is_zdr);
    sanitize_tool_calls(&mut parsed.req.messages);
    for msg in &mut parsed.req.messages {
        msg.sanitize_name();
    }
    inject_deepseek_reasoning_if_needed(&mut parsed.req);

    // Security (audit H-9): redact PII from the sidecar identity fields
    // (`user`, Anthropic `metadata.user_id`) before the request is frozen
    // into its shared Arc and raw bytes, so formatters, translations and
    // recordings cannot leak what the messages redactor scrubbed.
    let pii_sidecar_changed = if let Some(engine) = state.pii_engine() {
        let pii_cfg = state.pii_config_arc();
        super::auth_sanitization::redact_pii_sidecar_fields_with_engine(
            &mut parsed.req,
            &engine,
            pii_cfg.pii_reversible,
        )
    } else {
        false
    };
    let effective_recording = state.is_recording() && !is_zdr;
    let bytes = if effective_recording {
        if pii_sidecar_changed {
            serde_json::to_vec(&parsed.req)
                .map(bytes::Bytes::from)
                .map_err(|e| {
                    // Internal failure (serializing our own redacted struct), not a
                    // client error: keep the detail in logs, answer the generic 500.
                    ApiError(CoreError::Internal(format!(
                        "re-serialize redacted request: {e}"
                    )))
                })?
        } else {
            bytes
        }
    } else {
        if is_zdr {
            openproxy_types::zdr::zeroize_bytes_if_unique(&mut bytes);
        }
        bytes::Bytes::new()
    };

    if parsed.req.model.is_empty() && parts.uri.path().starts_with("/v1/images") {
        parsed.req.model = "dall-e-2".to_string();
    }

    let requested_model = parsed.req.model.clone();
    let mut pre_resolved_plan = None;
    if let Some(token) = &auth_result {
        if !token
            .key
            .scopes
            .iter()
            .any(|s| s == "chat" || s == "manage")
        {
            return Err(ApiError(CoreError::Auth(
                "api key lacks required scope".into(),
            )));
        }

        // A combo that passed the key's combo allowlist (`is_combo_allowed`)
        // is authorized as a combo: the model-name gate does not apply to it.
        pre_resolved_plan =
            verify_combo_authorization(&state, Some(token), &requested_model, true).await?;
        let combo_allowed = matches!(
            pre_resolved_plan,
            Some(openproxy_core::routing::RoutingPlan::Combo { combo_id, .. })
                if combo_id.0 != openproxy_core::routing::SYNTHETIC_COMBO_ID
        );
        if !combo_allowed && !token.is_model_allowed(&requested_model, None) {
            return Err(ApiError(CoreError::Auth(format!(
                "model '{requested_model}' not allowed or blacklisted for this key"
            ))));
        }
    }

    if let Some(plan) = pre_resolved_plan {
        parts
            .extensions
            .insert(super::routing::PreResolvedRoutingPlan {
                model: requested_model,
                legacy_combo_name: None,
                provider_override: None,
                account_override: None,
                plan,
            });
    }

    parts.extensions.insert(ParsedChatRequest {
        parsed: Arc::new(parsed.into_inner()),
        bytes,
        zdr: is_zdr,
    });
    if let Some(res) = auth_result {
        parts.extensions.insert(res);
    }

    let req = axum::extract::Request::from_parts(parts, axum::body::Body::empty());
    Ok(next.run(req).await)
}

/// Header-only API-key gate for non-chat `/v1` endpoints (images, embeddings,
/// audio, systemone).
///
/// Unlike [`auth_middleware`], this middleware authenticates the caller from
/// the `Authorization` header alone and never reads or buffers the request
/// body, so an unauthenticated client is rejected with 401 **before** any
/// expensive per-endpoint work (body buffering, remote fetches, multipart
/// parsing) can start. Model- and combo-level authorization stays in the
/// handlers, which run after the body has been parsed.
///
/// Security: without this gate, `POST /v1/images/edits` and
/// `POST /v1/images/variations` fetched attacker-supplied remote URLs before
/// authenticating (OP-01), and the JSON/multipart extractors of the media
/// endpoints buffered 32-64 MiB request bodies from unauthenticated clients
/// (OP-02).
pub async fn key_auth_middleware(
    State(state): State<AppState>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Result<axum::response::Response, crate::error::ApiError> {
    let (parts, body) = req.into_parts();
    let auth_result = authenticate(&state, &parts.headers).await?;
    let mut req = axum::extract::Request::from_parts(parts, body);
    if let Some(res) = auth_result {
        req.extensions_mut().insert(res);
    }
    Ok(next.run(req).await)
}

#[cfg(test)]
#[path = "../../tests/unit/middleware__auth__tests.rs"]
mod tests;
