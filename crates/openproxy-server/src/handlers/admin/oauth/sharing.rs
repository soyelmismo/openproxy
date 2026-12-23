//! River Pilot data-sharing consent (`/admin/api/oauth/{provider}/sharing`).
//!
//! River's free hosted offer refuses every inference call with
//! `sharing_required` until the account owner accepts data sharing. Signing in
//! with OAuth does not turn it on: the service answers a state on
//! `GET /v1/account/sharing` (`offered`, `enabled`, `version`, `epoch`,
//! `account`, wording) and the owner answers it with a `PUT` that echoes the
//! state it is answering. These handlers expose exactly that round-trip so the
//! dashboard can show the service's own wording and send the user's answer.
//!
//! The consent is never taken on the operator's behalf: `PUT` only runs when
//! the caller sends `enabled: true` after a `GET` of that same account, and the
//! state it answers is the one just read.

use crate::handlers::admin::{AccountId, ApiError, AppState, CoreError, ProviderId};

use axum::{
    Json,
    extract::{Path, State},
};
use openproxy_core::accounts as core_accounts;
use openproxy_core::oauth::OAuthProvider;
use openproxy_adapters::upstream::{
    CancellationToken, TimeoutProfile, UpstreamClient, UpstreamRequest,
};
use std::sync::Arc;

/// The one provider whose hosted offer gates inference on data sharing.
pub const SHARING_PROVIDER: &str = "river-pilot";

/// Answer of `GET /v1/account/sharing`, kept verbatim so the dashboard shows the
/// service's own wording rather than wording invented here.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SharingState {
    #[serde(default)]
    pub offered: bool,
    #[serde(default)]
    pub required: Option<bool>,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub version: serde_json::Value,
    #[serde(default)]
    pub revision: u64,
    #[serde(default)]
    pub epoch: Option<String>,
    #[serde(default)]
    pub account: Option<String>,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub disclosure: String,
    #[serde(default)]
    pub policy_url: Option<String>,
    #[serde(default)]
    pub offer: Option<serde_json::Value>,
}

impl SharingState {
    /// A state the user can actually answer: River needs a title to show and a
    /// `version` to recognise which wording was answered.
    pub fn answerable(&self) -> bool {
        !self.title.trim().is_empty() && valid_version(&self.version)
    }
}

fn valid_version(version: &serde_json::Value) -> bool {
    version.is_number()
        || version
            .as_str()
            .is_some_and(|text| !text.trim().is_empty())
}

fn sharing_url(provider_impl: &openproxy_core::oauth::OAuthProviderEnum) -> Result<String, ApiError> {
    provider_impl.sharing_url().ok_or_else(|| {
        ApiError(CoreError::Validation(format!(
            "provider '{SHARING_PROVIDER}' has no data-sharing endpoint"
        )))
    })
}

fn ensure_sharing_provider(provider: &str) -> Result<(), ApiError> {
    if provider != SHARING_PROVIDER {
        return Err(ApiError(CoreError::Validation(format!(
            "provider '{provider}' has no data-sharing settings; only '{SHARING_PROVIDER}' offers them"
        ))));
    }
    Ok(())
}

/// Account that owns a signed-in session for this provider, or 404.
async fn load_oauth_account(
    s: &AppState,
    provider: &str,
    account_id: i64,
) -> Result<core_accounts::Account, ApiError> {
    let pool = Arc::clone(s.db_pool());
    let master_key = Arc::clone(s.master_key());
    let provider_owned = provider.to_string();
    let provider_id = ProviderId::new(provider_owned.as_str());
    tokio::task::spawn_blocking(move || {
        let r = pool.reader();
        let account = core_accounts::get(&r, AccountId::new(account_id), master_key.as_ref())?
            .ok_or_else(|| {
                ApiError(CoreError::AccountNotFound(account_id))
            })?;
        if account.provider_id != provider_id {
            return Err(ApiError(CoreError::Validation(format!(
                "account {account_id} belongs to provider '{}', not '{provider_owned}'",
                account.provider_id.as_str()
            ))));
        }
        if account.auth_type.as_ref() != "oauth" {
            return Err(ApiError(CoreError::Validation(format!(
                "account {account_id} is signed in with an API key; data sharing applies to OAuth accounts only"
            ))));
        }
        Ok(account)
    })
    .await
    .map_err(|e| ApiError(CoreError::Internal(format!("spawn failed: {e}"))))?
}

/// Decrypt the account's access token, refreshing it first when it is expired
/// or about to expire so a stale token never surfaces as a 401 here.
async fn account_access_token(
    s: &AppState,
    account: core_accounts::Account,
) -> Result<String, ApiError> {
    let token = super::refresh_oauth_if_needed(s, account, &ProviderId::new(SHARING_PROVIDER)).await;
    if token.trim().is_empty() {
        return Err(ApiError(CoreError::Validation(
            "account has no usable River access token; sign in again".into(),
        )));
    }
    Ok(token)
}

fn bearer_request(
    url: String,
    token: &str,
    method: http::Method,
    body: Option<serde_json::Value>,
) -> Result<UpstreamRequest, ApiError> {
    let mut req = match method {
        http::Method::GET => UpstreamRequest::get_json(url),
        http::Method::PUT => {
            let body = body.unwrap_or(serde_json::Value::Null);
            let bytes = serde_json::to_vec(&body)
                .map_err(|e| ApiError(CoreError::Internal(format!("serialize sharing body: {e}"))))?;
            let mut req = UpstreamRequest::post_json(url, bytes::Bytes::from(bytes));
            req.method = http::Method::PUT;
            req
        }
        _ => {
            return Err(ApiError(CoreError::Internal(
                "unsupported sharing method".into(),
            )));
        }
    };
    req.headers.insert(
        http::header::ACCEPT,
        http::HeaderValue::from_static("application/json"),
    );
    if let Ok(value) =
        http::HeaderValue::from_str(&openproxy_adapters::adapters::river::river_user_agent())
    {
        req.headers.insert(http::header::USER_AGENT, value);
    }
    if let Ok(value) = openproxy_adapters::upstream::bearer_header_value(token) {
        req.headers.insert(http::header::AUTHORIZATION, value);
    }
    Ok(req)
}

async fn send_sharing_request(
    s: &AppState,
    req: UpstreamRequest,
) -> Result<(http::StatusCode, String), ApiError> {
    let upstream: Arc<UpstreamClient> = Arc::clone(s.upstream_client());
    let cancel = CancellationToken::new();
    let response = upstream
        .call(req, TimeoutProfile::OAuth, cancel)
        .await
        .map_err(|e| ApiError(CoreError::UpstreamConnection(format!("river sharing: {e}"))))?;
    let status = response.status;
    let body = response
        .collect()
        .await
        .map_err(|e| ApiError(CoreError::UpstreamConnection(format!("river sharing body: {e}"))))?;
    Ok((status, String::from_utf8_lossy(&body).into_owned()))
}

fn parse_state(body: &str) -> Result<SharingState, ApiError> {
    serde_json::from_str::<SharingState>(body).map_err(|e| {
        ApiError(CoreError::UpstreamConnection(format!(
            "river sharing response is not a state: {e}"
        )))
    })
}

/// River's refusal, classified with the same provider-scoped policy the
/// inference path uses, so a structural code (`not_allowed`, `blocked`, …)
/// keeps its hard-skip class and a 401 reads as a dead credential.
fn upstream_refusal(status: http::StatusCode, body: &str) -> ApiError {
    let class = openproxy_pipeline::error_classification::classify_upstream_error_for_provider(
        Some(SHARING_PROVIDER),
        status.as_u16(),
        body,
    );
    ApiError(CoreError::upstream_error_classified(
        status.as_u16(),
        SHARING_PROVIDER,
        "account/sharing",
        body.to_string(),
        false,
        class,
    ))
}

fn sharing_json(
    provider: &str,
    account_id: i64,
    state: &SharingState,
    changed: bool,
) -> serde_json::Value {
    serde_json::json!({
        "account_id": account_id,
        "provider": provider,
        "offered": state.offered,
        "required": state.required,
        "enabled": state.enabled,
        "version": state.version,
        "epoch": state.epoch,
        "account": state.account,
        "email": state.email,
        "title": state.title,
        "disclosure": state.disclosure,
        "policy_url": state.policy_url,
        "offer": state.offer,
        "revision": state.revision,
        "answerable": state.answerable(),
        "changed": changed,
    })
}

async fn read_sharing_state(
    s: &AppState,
    url: String,
    token: &str,
) -> Result<SharingState, ApiError> {
    let req = bearer_request(url, token, http::Method::GET, None)?;
    let (status, body) = send_sharing_request(s, req).await?;
    if !status.is_success() {
        return Err(upstream_refusal(status, &body));
    }
    parse_state(&body)
}

/// `GET /admin/api/oauth/{provider}/sharing?account_id=N` — the account's current
/// data-sharing state, straight from River.
pub async fn oauth_sharing_get(
    State(s): State<AppState>,
    Path(provider): Path<String>,
    axum::extract::Query(query): axum::extract::Query<std::collections::BTreeMap<String, String>>,
) -> Result<Json<serde_json::Value>, ApiError> {
    ensure_sharing_provider(&provider)?;
    let account_id = parse_account_id(&query)?;
    let account = load_oauth_account(&s, &provider, account_id).await?;
    let provider_impl = river_provider_impl(&s)?;
    let url = sharing_url(&provider_impl)?;
    let token = account_access_token(&s, account).await?;

    let state = read_sharing_state(&s, url, &token).await?;
    Ok(Json(sharing_json(&provider, account_id, &state, false)))
}

/// `PUT /admin/api/oauth/{provider}/sharing` — send the account owner's answer
/// to the state they were shown.
///
/// Body: `{"account_id": N, "enabled": true, "version": <shown>, "epoch": ...,
/// "account": ...}`. The `version`/`epoch`/`account` the dashboard shows are
/// echoed back, the handler re-reads River's state and refuses to answer
/// anything the user was not shown. `changed: true` in the answer means River
/// moved underneath the user: the body carries the new wording and nothing was
/// sent. The consent is never taken on the operator's behalf; only the operator
/// clicking Accept sends `enabled: true`.
pub async fn oauth_sharing_put(
    State(s): State<AppState>,
    Path(provider): Path<String>,
    Json(input): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    ensure_sharing_provider(&provider)?;
    let account_id = input
        .get("account_id")
        .and_then(serde_json::Value::as_i64)
        .ok_or_else(|| ApiError(CoreError::Validation("missing 'account_id' integer".into())))?;
    let enabled = input
        .get("enabled")
        .and_then(serde_json::Value::as_bool)
        .ok_or_else(|| ApiError(CoreError::Validation("missing 'enabled' boolean".into())))?;
    let shown = ShownState::from_input(&input)?;

    let account = load_oauth_account(&s, &provider, account_id).await?;
    let provider_impl = river_provider_impl(&s)?;
    let url = sharing_url(&provider_impl)?;
    let token = account_access_token(&s, account).await?;

    // Read what River holds now, so the answer lands on the state the user was
    // shown and on nothing else.
    let current = read_sharing_state(&s, url.clone(), &token).await?;
    if !shown.matches(&current) {
        return Ok(Json(sharing_json(&provider, account_id, &current, true)));
    }
    if enabled {
        if !current.offered || !current.answerable() {
            return Err(ApiError(CoreError::Validation(
                "River does not offer data sharing to this account right now".into(),
            )));
        }
    } else if !valid_version(&shown.version) {
        return Err(ApiError(CoreError::Validation(
            "turning data sharing off needs the state version that was shown".into(),
        )));
    }

    let mut payload = serde_json::json!({
        "enabled": enabled,
        "version": shown.version,
    });
    if let Some(epoch) = &shown.epoch {
        payload["epoch"] = serde_json::json!(epoch);
    }
    if let Some(subject) = &shown.account {
        payload["account"] = serde_json::json!(subject);
    }

    let put_req = bearer_request(url.clone(), &token, http::Method::PUT, Some(payload))?;
    let (status, body) = send_sharing_request(&s, put_req).await?;

    if status.is_success() {
        // River may answer with the new state, or with nothing we can read:
        // read it back rather than guessing.
        let updated = match parse_state(&body) {
            Ok(state) => state,
            Err(_) => read_sharing_state(&s, url, &token).await.map_err(|e| {
                ApiError(CoreError::UpstreamConnection(format!(
                    "River accepted the change but its state could not be read back: {}",
                    e.0
                )))
            })?,
        };
        return Ok(Json(sharing_json(&provider, account_id, &updated, false)));
    }

    if status.is_client_error() && status != http::StatusCode::UNAUTHORIZED {
        // River refused the answer because it holds another state now: read it
        // and let the user see the new wording before answering again. Nothing
        // is re-sent on its own. If the state is still what the user saw, the
        // refusal is a real error and is reported as one.
        if let Ok(fresh) = read_sharing_state(&s, url, &token).await
            && !shown.matches(&fresh)
        {
            return Ok(Json(sharing_json(&provider, account_id, &fresh, true)));
        }
    }
    Err(upstream_refusal(status, &body))
}

/// The state the dashboard showed and the user is answering.
struct ShownState {
    version: serde_json::Value,
    epoch: Option<String>,
    account: Option<String>,
}

impl ShownState {
    fn from_input(input: &serde_json::Value) -> Result<Self, ApiError> {
        let version = input.get("version").cloned().unwrap_or(serde_json::Value::Null);
        if !valid_version(&version) {
            return Err(ApiError(CoreError::Validation(
                "missing 'version' of the data-sharing state being answered".into(),
            )));
        }
        let text = |key: &str| {
            input
                .get(key)
                .and_then(serde_json::Value::as_str)
                .map(str::to_string)
        };
        Ok(Self {
            version,
            epoch: text("epoch"),
            account: text("account"),
        })
    }

    /// The answer names the state River holds now; anything else is a state
    /// the user has not seen and must not be answered.
    fn matches(&self, current: &SharingState) -> bool {
        self.version == current.version
            && self.epoch == current.epoch
            && self.account == current.account
    }
}

fn river_provider_impl(
    s: &AppState,
) -> Result<openproxy_core::oauth::OAuthProviderEnum, ApiError> {
    s.oauth_provider_registry()
        .get(SHARING_PROVIDER)
        .ok_or_else(|| {
            ApiError(CoreError::Internal(format!(
                "OAuth provider '{SHARING_PROVIDER}' is not registered"
            )))
        })
}

fn parse_account_id(
    query: &std::collections::BTreeMap<String, String>,
) -> Result<i64, ApiError> {
    query
        .get("account_id")
        .ok_or_else(|| ApiError(CoreError::Validation("missing 'account_id' query parameter".into())))?
        .parse::<i64>()
        .map_err(|_| ApiError(CoreError::Validation("'account_id' must be an integer".into())))
}

#[cfg(test)]
#[path = "../../../../tests/unit/handlers__admin__oauth__sharing_tests.rs"]
mod sharing_tests;
