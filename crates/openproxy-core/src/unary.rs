//! Shared unary execution primitives: target resolution, API key retrieval,
//! circuit breaker / cooldown checking, and standard usage logging.

use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Instant;

use bytes::Bytes;
use openproxy_adapters::adapters::ProviderAdapterEnum;
use openproxy_adapters::upstream::{
    CancellationToken, TimeoutProfile, UpstreamClient, UpstreamRequest, UpstreamResponse,
};
use openproxy_db::DbPool;
use openproxy_db::secrets::MasterKey;
use openproxy_pipeline::circuit_breaker::{CircuitBreakerKey, CircuitBreakerRegistry, Health};
use openproxy_types::{
    CoreError, EndpointKind, ModelId, Result, TargetFormat,
    ids::{AccountId, ApiKeyId, ComboId, ComboTargetId, ModelRowId, ProviderId, RequestId},
};

use crate::{
    accounts, models, providers,
    routing::{self, RoutingPlan},
};

mod budget;
mod credit;
mod usage;

pub use budget::{BudgetQuote, HostLocal, UnaryCharge};
pub use credit::UnaryCreditLease;
pub use usage::{
    UnaryAttemptMeta, UnaryUsageArgs, UnaryUsageArgsBuilder, record_unary_target_success_async,
    record_unary_usage, record_unary_usage_async,
};

/// The infrastructure every unary executor shares: storage, adapters, the HTTP
/// client, the circuit breaker, and the master key for credential decryption.
///
/// Grouped into one struct so adding a knob that only some endpoints need —
/// like `recording` on `/v1/embeddings` — does not push the signature past the
/// argument-count lint. The endpoints that still take five separate parameters
/// can be migrated here one at a time.
#[derive(Clone, Copy)]
pub struct UnaryDeps<'a> {
    pub db_pool: &'a DbPool,
    pub adapters: &'a [ProviderAdapterEnum],
    pub upstream_client: &'a Arc<UpstreamClient>,
    pub circuit_breaker: &'a CircuitBreakerRegistry,
    pub master_key: &'a MasterKey,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnaryTarget {
    pub provider: ProviderId,
    pub account_id: Option<AccountId>,
    pub model_row_id: Option<ModelRowId>,
    pub combo_target_id: Option<ComboTargetId>,
    pub upstream_model: String,
    pub combo_id: Option<ComboId>,
}

pub type AudioTarget = UnaryTarget;
pub type AudioTargets = UnaryTarget;
pub type ImageTarget = UnaryTarget;
pub type ImageTargets = UnaryTarget;
pub type EmbeddingTarget = UnaryTarget;
pub type EmbeddingTargets = UnaryTarget;

fn is_target_allowed(
    key: Option<&crate::api_keys::ApiKey>,
    combo_id: ComboId,
    provider: &str,
    model: &str,
) -> bool {
    let Some(key) = key else { return true };
    if combo_id.0 != routing::SYNTHETIC_COMBO_ID && key.is_combo_allowed(combo_id.0) {
        return true;
    }
    if key.is_provider_allowed(provider) {
        return key.is_model_allowed(model, Some(provider));
    }
    key.only_whitelisted
        && !key.is_provider_blacklisted(provider)
        && key.is_model_allowed(model, Some(provider))
}

fn resolve_single_target(
    r: &rusqlite::Connection,
    target: openproxy_types::ComboTarget,
    req_model: &str,
    combo_id: ComboId,
    maybe_key: Option<&crate::api_keys::ApiKey>,
) -> Option<UnaryTarget> {
    let (provider, upstream_model, model_row_id) = if let Some(model_row_id) = target.model_row_id {
        let model = models::get_by_row_id(r, model_row_id).ok().flatten()?;
        (
            model.provider_id,
            model.model_id.as_str().to_string(),
            Some(model_row_id),
        )
    } else {
        (target.provider_id.clone(), req_model.to_string(), None)
    };

    if !is_target_allowed(maybe_key, combo_id, provider.as_str(), &upstream_model) {
        return None;
    }

    Some(UnaryTarget {
        provider,
        account_id: target.account_id,
        model_row_id,
        combo_target_id: Some(target.id),
        upstream_model,
        combo_id: Some(combo_id),
    })
}

fn resolve_combo_plan(
    r: &rusqlite::Connection,
    combo_id: ComboId,
    targets: Vec<openproxy_types::ComboTarget>,
    req_model: &str,
    api_key_id: Option<ApiKeyId>,
    endpoint_kind: EndpointKind,
) -> Result<Vec<UnaryTarget>> {
    let targets = routing::flatten_targets(r, targets)
        .map_err(|e| CoreError::Validation(format!("flatten_targets failed: {e}")))?;
    let targets = routing::expand_account_rotation(r, targets)
        .map_err(|e| CoreError::Validation(format!("expand_account_rotation failed: {e}")))?;

    let maybe_key =
        api_key_id.and_then(|key_id| crate::api_keys::get_by_id(r, key_id).ok().flatten());

    let unary_targets: Vec<UnaryTarget> = targets
        .into_iter()
        .filter_map(|t| resolve_single_target(r, t, req_model, combo_id, maybe_key.as_ref()))
        .collect();

    if unary_targets.is_empty() {
        return Err(CoreError::Validation(format!(
            "combo has no permitted target suitable for {endpoint_kind}"
        )));
    }
    Ok(unary_targets)
}

fn handle_model_not_found(
    db_pool: &DbPool,
    api_key_id: Option<ApiKeyId>,
    model: &str,
    hint: Option<&str>,
    endpoint_kind: EndpointKind,
    started: Instant,
) -> Result<Vec<UnaryTarget>> {
    record_unary_usage(
        db_pool,
        &UnaryUsageArgs::builder(&ProviderId::new(""), model, endpoint_kind)
            .request_id(RequestId::new())
            .api_key_id(api_key_id)
            .status_code(404)
            .error_msg(Some("model_not_found".to_string()))
            .total_ms(started.elapsed().as_millis() as u64)
            .build(),
    );
    // `ModelNotFound`'s Display already renders the "model not found:"
    // prefix — passing a prefixed string duplicated the phrase for the client
    // ("model not found: provider=<unknown> model=model not found: gpt-4").
    let mut model_field = model.to_string();
    if let Some(h) = hint {
        let _ = write!(model_field, " (hint: {h})");
    }
    Err(CoreError::ModelNotFound {
        provider: "<unknown>".into(),
        model: model_field,
    })
}

pub fn resolve_unary_targets(
    db_pool: &DbPool,
    routing_plan: RoutingPlan,
    req_model: &str,
    endpoint_kind: EndpointKind,
    api_key_id: Option<ApiKeyId>,
    started: Instant,
) -> Result<Vec<UnaryTarget>> {
    match routing_plan {
        RoutingPlan::Combo {
            combo_id, targets, ..
        } => {
            let r = db_pool.reader();
            resolve_combo_plan(&r, combo_id, targets, req_model, api_key_id, endpoint_kind)
        }
        RoutingPlan::NotFound { model, hint } => handle_model_not_found(
            db_pool,
            api_key_id,
            &model,
            hint.as_deref(),
            endpoint_kind,
            started,
        ),
    }
}

/// Preserve the synchronous resolution contract without running its queries or
/// not-found usage write on a Tokio worker.
pub async fn resolve_unary_targets_async(
    db_pool: &DbPool,
    routing_plan: RoutingPlan,
    req_model: &str,
    endpoint_kind: EndpointKind,
    api_key_id: Option<ApiKeyId>,
    started: Instant,
) -> Result<Vec<UnaryTarget>> {
    let pool = db_pool.clone();
    let model = req_model.to_owned();
    tokio::task::spawn_blocking(move || {
        resolve_unary_targets(
            &pool,
            routing_plan,
            &model,
            endpoint_kind,
            api_key_id,
            started,
        )
    })
    .await
    .map_err(|error| CoreError::Internal(format!("unary resolution join failed: {error}")))?
}

pub fn resolve_api_key(
    db_pool: &DbPool,
    master_key: &MasterKey,
    account_id: Option<AccountId>,
    provider_id: &ProviderId,
) -> Result<String> {
    let conn = db_pool.reader();
    resolve_api_key_on_connection(&conn, master_key, account_id, provider_id)
}

fn resolve_api_key_on_connection(
    conn: &rusqlite::Connection,
    master_key: &MasterKey,
    account_id: Option<AccountId>,
    provider_id: &ProviderId,
) -> Result<String> {
    match account_id {
        Some(id) => accounts::decrypt_api_key(conn, id, master_key),
        None => match providers::get(conn, provider_id)? {
            Some(p) if matches!(p.auth_type, providers::AuthType::None) => Ok(String::new()),
            _ => Err(CoreError::Auth(format!(
                "no api key available for provider '{provider_id}'"
            ))),
        },
    }
}

/// Retrieve credentials without acquiring a SQLite guard on the Tokio worker.
pub async fn resolve_api_key_async(
    db_pool: &DbPool,
    master_key: &MasterKey,
    account_id: Option<AccountId>,
    provider_id: &ProviderId,
) -> Result<String> {
    let master_key = master_key.clone();
    let provider_id = provider_id.clone();
    db_pool
        .spawn_read(move |conn| {
            resolve_api_key_on_connection(conn, &master_key, account_id, &provider_id)
        })
        .await
}

fn is_account_unhealthy(
    circuit_breaker: &CircuitBreakerRegistry,
    account_id: Option<AccountId>,
) -> bool {
    if let Some(id) = account_id
        && circuit_breaker.is_healthy(CircuitBreakerKey::Account(id)) == Health::Unhealthy
    {
        tracing::debug!(?id, "Account is unhealthy via circuit breaker, skipping");
        return true;
    }
    false
}

pub fn is_target_available(
    db_pool: &DbPool,
    circuit_breaker: &CircuitBreakerRegistry,
    account_id: Option<AccountId>,
    combo_target_id: Option<ComboTargetId>,
) -> bool {
    if is_account_unhealthy(circuit_breaker, account_id) {
        return false;
    }
    if let Some(target_id) = combo_target_id {
        let is_cooling_down = {
            let r = db_pool.reader();
            is_target_cooling_down(&r, target_id)
        };
        if is_cooling_down {
            tracing::debug!("Combo target {target_id:?} is in cooldown, skipping");
            return false;
        }
    }
    true
}

fn is_target_cooling_down(conn: &rusqlite::Connection, target_id: ComboTargetId) -> bool {
    conn.query_row(
        "SELECT COUNT(*) FROM target_cooldowns WHERE combo_target_id = ?1 AND datetime(cooldown_until) > datetime('now')",
        rusqlite::params![target_id.0],
        |row| row.get::<_, i64>(0),
    )
    .is_ok_and(|count| count > 0)
}

/// Async counterpart preserving fail-open cooldown query behavior.
pub async fn is_target_available_async(
    db_pool: &DbPool,
    circuit_breaker: &CircuitBreakerRegistry,
    account_id: Option<AccountId>,
    combo_target_id: Option<ComboTargetId>,
) -> bool {
    if is_account_unhealthy(circuit_breaker, account_id) {
        return false;
    }
    let Some(target_id) = combo_target_id else {
        return true;
    };
    let is_cooling_down = db_pool
        .spawn_read(move |conn| Ok(is_target_cooling_down(conn, target_id)))
        .await
        .unwrap_or(false);
    if is_cooling_down {
        tracing::debug!(?target_id, "Combo target is in cooldown, skipping");
    }
    !is_cooling_down
}

/// Availability check and circuit-breaker failure recording for unary endpoints
/// (images, audio, embeddings).
#[macro_export]
macro_rules! guarded_unary_target {
    (check: $db_pool:expr, $circuit_breaker:expr, $target:expr $(,)?) => {
        if !$crate::unary::is_target_available(
            $db_pool,
            $circuit_breaker,
            $target.account_id,
            $target.combo_target_id,
        ) {
            continue;
        }
    };
    (check_async: $db_pool:expr, $circuit_breaker:expr, $target:expr $(,)?) => {
        if !$crate::unary::is_target_available_async(
            $db_pool,
            $circuit_breaker,
            $target.account_id,
            $target.combo_target_id,
        )
        .await
        {
            continue;
        }
    };
    (record_failure: $circuit_breaker:expr, $target:expr $(,)?) => {
        if let Some(account_id) = $target.account_id {
            $circuit_breaker.record_failure(
                openproxy_pipeline::circuit_breaker::CircuitBreakerKey::Account(account_id),
            );
        }
    };
    (record_success: $circuit_breaker:expr, $target:expr $(,)?) => {
        if let Some(account_id) = $target.account_id {
            $circuit_breaker.record_success(
                openproxy_pipeline::circuit_breaker::CircuitBreakerKey::Account(account_id),
            );
        }
    };
}

pub fn apply_adapter_headers(
    req: &mut UpstreamRequest,
    adapter: &ProviderAdapterEnum,
    api_key: &str,
    upstream_model_id: &str,
    skip_content_type: bool,
) {
    for (k, v) in adapter.build_headers(
        api_key,
        TargetFormat::Openai,
        &ModelId::new(upstream_model_id),
    ) {
        if skip_content_type && k.eq_ignore_ascii_case("content-type") {
            continue;
        }
        if let (Ok(name), Ok(val)) = (
            axum::http::HeaderName::from_bytes(k.as_bytes()),
            axum::http::HeaderValue::from_str(&v),
        ) {
            req.headers.insert(name, val);
        }
    }

    for (k, v) in &adapter.config().extra_headers {
        if let Ok(hn) = axum::http::HeaderName::from_bytes(k.as_bytes())
            && let Ok(hv) = axum::http::HeaderValue::from_str(v)
        {
            req.headers.insert(hn, hv);
        }
    }
}

pub async fn call_unary_upstream(
    upstream_client: &Arc<UpstreamClient>,
    adapter: &ProviderAdapterEnum,
    upstream_url: &str,
    api_key: &str,
    upstream_model_id: &str,
    payload: Bytes,
    skip_content_type: bool,
) -> Result<UpstreamResponse> {
    let mut upstream_req = UpstreamRequest::post_json(upstream_url, payload);
    apply_adapter_headers(
        &mut upstream_req,
        adapter,
        api_key,
        upstream_model_id,
        skip_content_type,
    );
    let cancel = CancellationToken::new();
    upstream_client
        .call(upstream_req, TimeoutProfile::Quota, cancel)
        .await
        .map_err(|e| CoreError::UpstreamConnection(format!("{upstream_url}: {e:?}")))
}

/// Strip characters that could inject headers or break quoted-string syntax in
/// `Content-Disposition` / `Content-Type` multipart part headers.
pub fn sanitize_header_token(raw: &str, fallback: &str) -> String {
    let cleaned: String = raw
        .chars()
        .filter(|&c| c != '\r' && c != '\n' && c != '"' && c != '\\' && !c.is_control())
        .collect();
    if cleaned.is_empty() {
        fallback.to_string()
    } else {
        cleaned
    }
}

/// File part descriptor for [`call_unary_multipart_upstream`].
pub struct MultipartFilePart<'a> {
    pub field_name: &'a str,
    pub file_name: &'a str,
    pub content_type: &'a str,
    pub bytes: &'a [u8],
}

/// Form fields and file parts for [`call_unary_multipart_upstream`].
pub struct MultipartUpstreamPayload<'a> {
    pub form_fields: &'a [(String, String)],
    pub files: &'a [MultipartFilePart<'a>],
    pub inject_model_field: bool,
}

/// Build and send a `multipart/form-data` upstream request shared by audio and
/// image edit/variation endpoints.
pub async fn call_unary_multipart_upstream(
    upstream_client: &Arc<UpstreamClient>,
    adapter: &ProviderAdapterEnum,
    upstream_url: &str,
    api_key: &str,
    upstream_model_id: &str,
    payload: MultipartUpstreamPayload<'_>,
) -> Result<UpstreamResponse> {
    let MultipartUpstreamPayload {
        form_fields,
        files,
        inject_model_field,
    } = payload;
    let boundary = format!("----OpenProxyFormBoundary{}", uuid::Uuid::new_v4().simple());
    let mut body = Vec::new();

    if inject_model_field || !form_fields.iter().any(|(k, _)| k == "model") {
        let safe_model = sanitize_header_token(upstream_model_id, "model");
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n{safe_model}\r\n"
            )
            .as_bytes(),
        );
    }

    for (name, val) in form_fields {
        if inject_model_field && name == "model" {
            continue;
        }
        let safe_name = sanitize_header_token(name, "field");
        body.extend_from_slice(
            format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{safe_name}\"\r\n\r\n{val}\r\n")
                .as_bytes(),
        );
    }

    for file in files {
        let safe_field = sanitize_header_token(file.field_name, "file");
        let safe_filename = sanitize_header_token(file.file_name, "upload.bin");
        let safe_ct = sanitize_header_token(file.content_type, "application/octet-stream");
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{safe_field}\"; filename=\"{safe_filename}\"\r\nContent-Type: {safe_ct}\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(file.bytes);
        body.extend_from_slice(b"\r\n");
    }
    body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());

    let mut upstream_req = UpstreamRequest::post_json(upstream_url, Bytes::from(body));
    apply_adapter_headers(&mut upstream_req, adapter, api_key, upstream_model_id, true);
    let content_type = format!("multipart/form-data; boundary={boundary}");
    if let Ok(hv) = axum::http::HeaderValue::from_str(&content_type) {
        upstream_req
            .headers
            .insert(axum::http::header::CONTENT_TYPE, hv);
    }
    let cancel = CancellationToken::new();
    upstream_client
        .call(upstream_req, TimeoutProfile::Quota, cancel)
        .await
        .map_err(|e| CoreError::UpstreamConnection(format!("{upstream_url}: {e:?}")))
}

/// Collect a unary upstream response body, recording circuit-breaker failure and
/// mapping HTTP status errors (>= 400) uniformly across unary endpoints.
pub async fn collect_unary_response(
    response: UpstreamResponse,
    circuit_breaker: &CircuitBreakerRegistry,
    target: &UnaryTarget,
    endpoint_label: &str,
) -> Result<(Bytes, u16)> {
    let status_code = response.status.as_u16();
    let body_bytes = response.collect().await.map_err(|e| {
        let err = CoreError::UpstreamConnection(format!("read body: {e:?}"));
        crate::guarded_unary_target!(record_failure: circuit_breaker, target);
        let sanitized = openproxy_types::redaction::sanitize_error_message(&format!("{err:?}"));
        tracing::warn!(
            "{endpoint_label} target body read failed: provider={}, error={}",
            target.provider,
            sanitized
        );
        err
    })?;

    if status_code >= 400 {
        crate::guarded_unary_target!(record_failure: circuit_breaker, target);
        let err_text = String::from_utf8_lossy(&body_bytes);
        let sanitized_err = openproxy_types::redaction::sanitize_error_message(&err_text);
        tracing::warn!(
            "{endpoint_label} target returned error status: provider={}, status={}, body={}",
            target.provider,
            status_code,
            sanitized_err
        );
        return Err(map_upstream_status_error(
            status_code,
            target.provider.as_str(),
            &target.upstream_model,
            &err_text,
        ));
    }

    Ok((body_bytes, status_code))
}

/// Serialize request and response payloads when body recording is enabled.
pub fn serialize_recorded_bodies<Req: serde::Serialize, Resp: serde::Serialize>(
    recording: bool,
    req: &Req,
    resp: &Resp,
) -> (Option<Bytes>, Option<serde_json::Value>) {
    if recording {
        (
            serde_json::to_vec(req).ok().map(Bytes::from),
            serde_json::to_value(resp).ok(),
        )
    } else {
        (None, None)
    }
}

pub fn map_upstream_status_error(
    status_code: u16,
    provider: &str,
    model: &str,
    err_body: &str,
) -> CoreError {
    let body_msg = if err_body.trim().is_empty() {
        format!("upstream status {status_code}")
    } else {
        err_body.to_string()
    };
    match status_code {
        429 => CoreError::RateLimited {
            provider: provider.to_string(),
            retry_after_ms: 1000,
            is_proxy_rotated: false,
        },
        401 | 403 => CoreError::Auth(body_msg),
        400 => CoreError::Validation(body_msg),
        _ => CoreError::upstream(status_code, provider, model, body_msg),
    }
}

pub(crate) struct UnaryRunConfig<'a> {
    pub model_name: &'a str,
    pub fallback_model_label: &'a str,
    pub endpoint_kind: EndpointKind,
    pub api_key_id: Option<ApiKeyId>,
}

pub(crate) struct AuthorizedUnaryAttempt {
    pub target: UnaryTarget,
    pub adapter: ProviderAdapterEnum,
    pub bound: Option<BudgetQuote>,
    pub attempt: usize,
}

/// Shared target-iteration runner for unary endpoints (audio, embeddings, images).
///
/// Centralizes prepaid credit admission, routing/target resolution, circuit-breaker
/// & cooldown gating, adapter lookup, per-target credit authorization (continuing to
/// the next target on failure), and final fallback error reporting.
pub(crate) struct UnaryTargetRunner<'a> {
    deps: UnaryDeps<'a>,
    targets: Vec<UnaryTarget>,
    index: usize,
    started: Instant,
    pub(crate) credit: UnaryCreditLease,
    last_error: Option<CoreError>,
}

impl<'a> UnaryTargetRunner<'a> {
    pub(crate) fn from_targets(
        deps: UnaryDeps<'a>,
        targets: Vec<UnaryTarget>,
        started: Instant,
        credit: UnaryCreditLease,
    ) -> Self {
        Self {
            deps,
            targets,
            index: 0,
            started,
            credit,
            last_error: None,
        }
    }

    pub(crate) async fn admit_and_resolve(
        deps: UnaryDeps<'a>,
        cfg: UnaryRunConfig<'_>,
    ) -> Result<Self> {
        let started = Instant::now();
        let credit = UnaryCreditLease::admit(deps.db_pool, cfg.api_key_id).await?;
        let routing_plan = routing::resolve_routing(deps.db_pool, cfg.model_name).await?;
        let targets = resolve_unary_targets_async(
            deps.db_pool,
            routing_plan,
            cfg.fallback_model_label,
            cfg.endpoint_kind,
            cfg.api_key_id,
            started,
        )
        .await?;
        Ok(Self::from_targets(deps, targets, started, credit))
    }

    pub(crate) fn started(&self) -> Instant {
        self.started
    }

    pub(crate) fn targets(&self) -> &[UnaryTarget] {
        &self.targets
    }

    pub(crate) fn record_error(&mut self, err: CoreError) {
        self.last_error = Some(err);
    }

    pub(crate) fn into_error(self) -> CoreError {
        self.last_error
            .unwrap_or_else(|| CoreError::Internal("No valid targets found".into()))
    }

    pub(crate) async fn next_authorized<'c, C, H>(
        &mut self,
        charge_for: C,
        host_local_for: H,
    ) -> Option<AuthorizedUnaryAttempt>
    where
        C: Fn(&UnaryTarget) -> UnaryCharge<'c>,
        H: Fn(&UnaryTarget) -> Option<HostLocal>,
    {
        while self.index < self.targets.len() {
            let target = self.targets[self.index].clone();
            self.index += 1;
            let attempt = self.index;

            crate::guarded_unary_target!(
                check_async: self.deps.db_pool,
                self.deps.circuit_breaker,
                target
            );

            let Some(adapter) = self
                .deps
                .adapters
                .iter()
                .find(|a| a.id() == &target.provider)
                .cloned()
            else {
                self.last_error = Some(CoreError::Internal(format!(
                    "no adapter registered for provider '{}'",
                    target.provider
                )));
                continue;
            };

            let bound = match self
                .credit
                .authorize_dispatch(
                    self.deps.db_pool,
                    &target,
                    charge_for(&target),
                    host_local_for(&target),
                )
                .await
            {
                Ok(bound) => bound,
                Err(error) => {
                    self.last_error = Some(error);
                    continue;
                }
            };

            return Some(AuthorizedUnaryAttempt {
                target,
                adapter,
                bound,
                attempt,
            });
        }
        None
    }
}

#[cfg(test)]
#[path = "../tests/unit/unary__tests.rs"]
mod tests;
