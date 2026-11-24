use super::{
    AccountId, ApiError, AppState, CoreError, Deserialize, ProviderId, refresh_oauth_if_needed,
    resolve_adapter, seed,
};
use axum::{
    Json,
    extract::{Path, Query, State},
    response::IntoResponse,
};
use openproxy_core::accounts as core_accounts;
use openproxy_core::admin as core_admin;
use openproxy_core::oauth::OAuthProvider;
use openproxy_core::providers as core_providers;
use std::sync::Arc;

#[derive(serde::Serialize)]
pub struct ProviderWithOAuth {
    #[serde(flatten)]
    pub provider: core_providers::Provider,
    pub oauth_flows: Option<Vec<String>>,
    pub metadata: openproxy_core::providers::ProviderMetadata,
    pub active_models: i64,
    pub total_models: i64,
    /// Furthest future `rate_limited_until` among the provider's active
    /// accounts (RFC3339), absent when nothing is parked right now. Drives
    /// the dashboard's "rate limited" badge.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rate_limited_until_max: Option<String>,
}

pub const PROVIDER_REFRESH_DEFAULT_TTL_SECS: i64 = 3_600;

/// Query string for `POST /admin/providers/:id/refresh`.
#[derive(Debug, Default, Deserialize)]
pub struct ProviderRefreshQuery {
    /// Cache TTL in seconds for the discovered rows. Defaults to 1 hour.
    pub ttl_seconds: Option<i64>,
    /// Account id whose API key is used. Required when the provider has more than
    /// one account; otherwise the first *healthy* account wins.
    pub account_id: Option<i64>,
}

pub fn router() -> axum::Router<AppState> {
    axum::Router::new()
        .route(
            "/",
            axum::routing::get(list_providers).post(create_provider),
        )
        .route(
            "/{id}/refresh",
            axum::routing::post(refresh_provider_models),
        )
        .route("/{id}/active", axum::routing::post(set_provider_active))
        .route(
            "/{id}/reset-rate-limits",
            axum::routing::post(reset_provider_rate_limits),
        )
        // Inside this router so it inherits `admin_auth_middleware` like every
        // other `/admin/api/*` route; the SPA fetches it with the Bearer header
        // and feeds the `<img>` an object URL (web `views/providers/shared.ts`).
        .route("/{id}/icon", axum::routing::get(get_provider_icon))
        .route(
            "/{id}",
            axum::routing::get(get_provider)
                .delete(delete_provider)
                .patch(update_provider),
        )
}

pub async fn list_providers(
    State(s): State<AppState>,
) -> Result<Json<Vec<ProviderWithOAuth>>, ApiError> {
    crate::error::run_blocking(move || {
        // Read-only SELECT — use the READER so the dashboard's catalog
        // polling doesn't serialize through the writer mutex.
        let r = s.db_pool().reader();
        let list = core_admin::list_providers(&r)?;
        let registry = s.oauth_provider_registry();
        let adapters = s.adapters();
        let enriched = list
            .into_iter()
            .map(|p| enrich_provider_with_oauth(p, registry.as_ref(), &adapters, &r))
            .collect();
        Ok(Json(enriched))
    })
    .await
}

/// Run a sync SQLite write against `db_pool` off the async runtime worker, then
/// trigger an in-memory adapter registry reload.
///
/// The closure body receives a borrowed `&Connection` via `$w` and must return
/// `Result<_, CoreError>`; it is moved into a blocking task so the body runs on a
/// thread-pool worker rather than the Tokio runtime.
///
/// The macro clones the `Arc<DbPool>` so the writer mutex is acquired off the
/// async runtime worker (AGENTS §4.3). `JoinError` maps to `CoreError::Internal`
/// so the operator sees a 500 instead of a panic. On success the adapter registry
/// is also rebuilt off-thread via a separate `spawn_blocking` call.
macro_rules! with_adapter_reload {
    ($state:expr, $pid:expr, $action:literal, |$w:ident| $body:expr) => {{
        let pool = std::sync::Arc::clone($state.db_pool());
        // `String` clone: the `move ||` closure below takes `$pid` by value while
        // the outer binding is still needed.
        let pid_for_log = $pid.to_string();
        let join_err_msg = concat!(
            "spawn_blocking join error after ",
            $action,
            ":"
        );
        let res: Result<_, $crate::error::ApiError> = tokio::task::spawn_blocking(move || {
            let $w = pool.writer();
            $body
        })
        .await
        .map_err(|e| {
            $crate::error::ApiError(openproxy_types::CoreError::Internal(format!(
                "{join_err_msg} {e}"
            )))
        })
        .and_then(|inner| inner.map_err($crate::error::ApiError));

        let res = res?;

        if let Err(e) = $state.rebuild_adapters().await {
            tracing::warn!(
                provider_id = %pid_for_log,
                error = %e,
                concat!("failed to reload adapter registry after ", $action)
            );
        } else {
            tracing::info!(
                provider_id = %pid_for_log,
                concat!("reloaded adapter registry after ", $action)
            );
        }
        res
    }};
}

pub async fn create_provider(
    State(s): State<AppState>,
    Json(input): Json<core_admin::CreateProviderInput>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let is_anonymous = input.auth_type.eq_ignore_ascii_case("none");
    let provider_id = input.id.clone();
    let id = with_adapter_reload!(s, &provider_id, "create_provider", |w| {
        core_admin::create_provider(&w, input)
    });

    if is_anonymous {
        spawn_background_provider_refresh(s, id.to_string(), None);
    }

    Ok(Json(serde_json::json!({ "id": id.as_str() })))
}

pub async fn get_provider(
    State(s): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<ProviderWithOAuth>, ApiError> {
    crate::error::run_blocking(move || {
        // Read-only SELECT — use the READER.
        let r = s.db_pool().reader();
        let id = ProviderId::new(id);
        let provider = core_providers::get(&r, &id)?
            .ok_or_else(|| CoreError::ProviderNotFound(id.to_string()))?;
        let registry = s.oauth_provider_registry();
        let adapters = s.adapters();
        let enriched = enrich_provider_with_oauth(provider, registry.as_ref(), &adapters, &r);
        Ok(Json(enriched))
    })
    .await
}

pub async fn get_provider_icon(
    State(s): State<AppState>,
    Path(id): Path<String>,
) -> impl IntoResponse {
    let pool = std::sync::Arc::clone(s.db_pool());
    let res = tokio::task::spawn_blocking(move || {
        let r = pool.reader();
        openproxy_db::providers::get_provider_favicon(&r, &id)
    })
    .await;

    match res {
        Ok(Ok(Some((mime, data)))) => (
            axum::http::StatusCode::OK,
            [
                (axum::http::header::CONTENT_TYPE, mime),
                // `private`: the response is credential-gated, so shared caches
                // must not serve it to other clients.
                (
                    axum::http::header::CACHE_CONTROL,
                    "private, max-age=86400".to_string(),
                ),
            ],
            data,
        )
            .into_response(),
        _ => axum::http::StatusCode::NOT_FOUND.into_response(),
    }
}

pub async fn delete_provider(
    State(s): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    // Fast-fail on built-in ids before opening a writer, reusing the service
    // layer's message so the dashboard's error toast is identical either way.
    if seed::is_builtin(&id) {
        return Err(ApiError(CoreError::Validation(format!(
            "provider '{id}' is a built-in and cannot be deleted. Use POST \
             /admin/providers/{id}/active with {{\"active\": false}} to \
             deactivate it instead."
        ))));
    }
    let pid = ProviderId::new(&id);
    // Clone for the `spawn_blocking` closure; the outer `pid` renders the response.
    let pid_for_body = pid.clone();
    with_adapter_reload!(s, pid.as_str(), "delete_provider", |w| {
        core_admin::delete_provider(&w, &pid_for_body)
    });
    Ok(Json(serde_json::json!({ "deleted": pid.as_str() })))
}

pub async fn set_provider_active(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<serde_json::Value>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let active = body
        .get("active")
        .and_then(serde_json::Value::as_bool)
        .ok_or_else(|| CoreError::Validation("missing 'active' bool".into()))?;
    let provider_id = ProviderId::new(&id);
    with_adapter_reload!(s, id.as_str(), "set_provider_active", |w| {
        core_admin::set_provider_active(&w, &provider_id, active)
    });

    #[cfg(feature = "laya-engine")]
    if id == "laya" {
        if active {
            openproxy_adapters::laya_engine::spawn_init_background();
        } else {
            tokio::task::spawn_blocking(openproxy_adapters::laya_engine::shutdown)
                .await
                .map_err(|e| CoreError::Internal(format!("Laya shutdown: {e}")))?;
        }
    }

    // Same live switch for the native embeddings engine: the provider row is the
    // only gate, and nothing is downloaded or loaded until the first request.
    #[cfg(feature = "embed-engine")]
    if id == "embeddinggemma" {
        if active {
            openproxy_adapters::embed_engine::spawn_init_background();
        } else {
            tokio::task::spawn_blocking(openproxy_adapters::embed_engine::shutdown)
                .await
                .map_err(|e| CoreError::Internal(format!("EmbeddingGemma shutdown: {e}")))?;
        }
    }

    Ok(Json(serde_json::json!({ "id": id, "active": active })))
}

pub async fn update_provider(
    State(s): State<AppState>,
    Path(id): Path<String>,
    Json(body): Json<core_admin::UpdateProviderInput>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let provider_id = ProviderId::new(&id);
    with_adapter_reload!(s, id.as_str(), "update_provider", |w| {
        core_admin::update_provider(&w, &provider_id, &body)
    });
    Ok(Json(serde_json::json!({ "id": id })))
}

/// Operator action: clear every parked `rate_limited_until` window of the
/// provider's accounts and wipe the in-memory predictive limiter (it re-learns
/// from fresh responses). No adapter reload needed: the switch and the parked
/// windows are read live per request, never cached in the adapter registry.
pub async fn reset_provider_rate_limits(
    State(s): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let provider_id = ProviderId::new(&id);
    let db_pool = Arc::clone(s.db_pool());
    let cleared = crate::error::run_blocking(move || {
        let w = db_pool.writer();
        core_admin::reset_provider_rate_limits(&w, &provider_id)
            .map_err(crate::error::ApiError::from)
    })
    .await?;
    s.predictive_limiter().clear_all();
    tracing::info!(
        provider_id = %id,
        cleared_accounts = cleared,
        "rate limits reset for provider (operator action)"
    );
    Ok(Json(
        serde_json::json!({ "id": id, "cleared_accounts": cleared }),
    ))
}

pub(crate) fn spawn_background_provider_refresh(
    s: AppState,
    provider_id: String,
    account_id: Option<i64>,
) {
    let supervisor = Arc::clone(s.supervisor());
    let pid_log = provider_id.clone();
    let admitted = supervisor
        .spawn_one_shot("background_provider_refresh", async move {
            let q = ProviderRefreshQuery {
                account_id,
                ttl_seconds: None,
            };
            match run_provider_refresh_with_favicon_mode(s, &provider_id, q, true).await {
                Ok(_) => {
                    tracing::info!(provider_id = %provider_id, "background provider refresh succeeded");
                }
                Err(e) => {
                    tracing::warn!(provider_id = %provider_id, error = %e, "background provider refresh failed");
                }
            }
        });
    if !admitted {
        tracing::warn!(
            provider_id = %pid_log,
            "supervisor is closed; rejecting background provider refresh"
        );
    }
}

async fn resolve_refresh_key_and_label(
    s: &AppState,
    provider: &ProviderId,
    selected_account_id: Option<AccountId>,
) -> Result<(String, String), ApiError> {
    let Some(account_id) = selected_account_id else {
        return Ok((String::new(), String::new()));
    };

    let worker_state = s.clone();
    let (account, api_key_res) = crate::error::run_blocking(move || {
        let s = worker_state;
        let r = s.db_pool().reader();
        let a = core_accounts::get(&r, account_id, s.master_key().as_ref())
            .map_err(ApiError)?
            .ok_or_else(|| ApiError(CoreError::AccountNotFound(account_id.0)))?;
        let key_res = if a.auth_type.as_ref() != "oauth" {
            core_accounts::decrypt_api_key(&r, account_id, s.master_key().as_ref())
                .map_err(ApiError)
        } else {
            Ok(String::new())
        };
        Ok((a, key_res))
    })
    .await?;

    let label = account.label.as_deref().unwrap_or_default().to_string();
    if provider.as_str() == "zai" {
        let metadata =
            openproxy_adapters::adapters::zai::ZaiTokens::from_provider_specific_and_args(
                "",
                None,
                account.oauth_provider_specific.as_deref(),
            );
        return Ok((
            metadata
                .autoclaw_credential()
                .unwrap_or_default()
                .to_owned(),
            label,
        ));
    }
    let api_key = if account.auth_type.as_ref() == "oauth" {
        refresh_oauth_if_needed(s, account, provider).await
    } else {
        api_key_res?
    };

    Ok((api_key, label))
}

async fn apply_provider_auto_activation(
    s: &AppState,
    provider: &ProviderId,
) -> Result<u64, ApiError> {
    let pool = std::sync::Arc::clone(s.db_pool());
    let pid = provider.clone();
    tokio::task::spawn_blocking(move || {
        let w = pool.writer();
        let p = core_providers::get(&w, &pid)?;
        let keyword = p.and_then(|pp| pp.auto_activate_keyword);
        let n =
            openproxy_db::models::apply_auto_activation_with_retry(&w, &pid, keyword.as_deref())?;
        Ok(n)
    })
    .await
    .map_err(|e| ApiError(CoreError::Internal(format!("join error: {e}"))))?
}

async fn fetch_favicon_if_needed(s: &AppState, provider: &ProviderId) {
    let pid_clone = provider.clone();
    let upstream_clone = std::sync::Arc::clone(s.upstream_client());
    let pool_clone = std::sync::Arc::clone(s.db_pool());
    // Blocking thread: the sync SQLite read must not land on a Tokio worker.
    let p_opt = {
        let pool = std::sync::Arc::clone(&pool_clone);
        let pid = pid_clone.clone();
        tokio::task::spawn_blocking(move || {
            core_providers::get(&pool.reader(), &pid).ok().flatten()
        })
        .await
        .ok()
        .flatten()
    };
    if let Some(p) = p_opt
        && !p.has_favicon
    {
        let _ = core_providers::fetch_and_cache_favicon(
            &pool_clone,
            &pid_clone,
            &p.base_url,
            &upstream_clone,
        )
        .await;
    }
}

fn spawn_favicon_fetch_if_needed(s: &AppState, provider: &ProviderId) {
    let supervisor = Arc::clone(s.supervisor());
    let s_clone = s.clone();
    let pid_clone = provider.clone();
    let admitted = supervisor.spawn_one_shot("favicon_fetch", async move {
        fetch_favicon_if_needed(&s_clone, &pid_clone).await;
    });
    if !admitted {
        tracing::warn!(provider_id = %provider, "supervisor is closed; rejecting favicon fetch");
    }
}

pub(crate) async fn run_provider_refresh(
    s: AppState,
    provider_id_str: &str,
    q: ProviderRefreshQuery,
) -> Result<Json<serde_json::Value>, ApiError> {
    run_provider_refresh_with_favicon_mode(s, provider_id_str, q, false).await
}

async fn run_provider_refresh_with_favicon_mode(
    s: AppState,
    provider_id_str: &str,
    q: ProviderRefreshQuery,
    inline_favicon: bool,
) -> Result<Json<serde_json::Value>, ApiError> {
    let provider = ProviderId::new(provider_id_str);
    let ttl_seconds = q.ttl_seconds.unwrap_or(PROVIDER_REFRESH_DEFAULT_TTL_SECS);

    let adapter = match resolve_adapter(&s, &provider, s.adapters().as_slice()).await {
        Ok(a) => a,
        Err(e) => return Err(ApiError(e)),
    };

    let (selected_account_id, _) =
        crate::handlers::admin::accounts::resolve_refresh_account(&s, &provider, &q).await?;

    let (api_key, account_label) =
        resolve_refresh_key_and_label(&s, &provider, selected_account_id).await?;

    let upsert = match core_admin::refresh_models(
        s.db_pool(),
        &provider,
        &api_key,
        &adapter,
        s.upstream_client(),
        ttl_seconds,
        &account_label,
    )
    .await
    {
        Ok(r) => r,
        Err(e) => return Err(ApiError(e)),
    };

    if inline_favicon {
        fetch_favicon_if_needed(&s, &provider).await;
    } else {
        spawn_favicon_fetch_if_needed(&s, &provider);
    }
    let activated = apply_provider_auto_activation(&s, &provider).await?;

    openproxy_types::models::publish_models_refreshed(
        openproxy_types::models::ModelsRefreshedEvent {
            provider_id: provider.clone(),
            models_refreshed: upsert.touched,
            new_model_ids: upsert.new_model_ids.iter().map(|id| id.0.clone()).collect(),
            models_activated: activated,
        },
    );

    Ok(Json(serde_json::json!({
        "provider": provider_id_str,
        "models_refreshed": upsert.touched,
        "new_model_ids": upsert.new_model_ids,
        "models_activated": activated,
    })))
}

fn enrich_provider_with_oauth(
    p: core_providers::Provider,
    registry: &openproxy_core::oauth::OAuthProviderRegistry,
    adapters: &[openproxy_adapters::adapters::ProviderAdapterEnum],
    r: &rusqlite::Connection,
) -> ProviderWithOAuth {
    let flows = if p.auth_type == openproxy_core::providers::AuthType::OAuth
        || registry.get(p.id.as_str()).is_some()
    {
        if let Some(oauth_impl) = registry.get(p.id.as_str()) {
            let mut f = Vec::new();
            match oauth_impl.flow() {
                openproxy_core::oauth::OAuthFlow::AuthorizationCodePkce => {
                    f.push("pkce".to_string());
                }
                openproxy_core::oauth::OAuthFlow::DeviceCode => {
                    f.push("device".to_string());
                }
                openproxy_core::oauth::OAuthFlow::AuthorizationCode => {
                    f.push("auth_code".to_string());
                }
            }
            Some(f)
        } else {
            None
        }
    } else {
        None
    };

    let metadata = adapters.iter().find(|a| a.id() == &p.id).map_or_else(
        || {
            // Fallback for custom providers missing from the adapter registry.
            let built_in = openproxy_core::providers::is_builtin(p.id.as_str());
            let mut meta = openproxy_core::providers::ProviderMetadata::custom_default();
            meta.built_in = built_in;
            meta.deletable = !built_in;
            meta
        },
        openproxy_adapters::ProviderAdapterEnum::metadata,
    );

    let model_counts = openproxy_db::models::count_by_provider(r, &p.id).unwrap_or_default();
    let rate_limited_until_max =
        openproxy_db::accounts::max_rate_limited_until_for_provider(r, &p.id);

    ProviderWithOAuth {
        provider: p,
        oauth_flows: flows,
        metadata,
        active_models: model_counts.active_models,
        total_models: model_counts.total_models,
        rate_limited_until_max,
    }
}

pub async fn refresh_provider_models(
    State(s): State<AppState>,
    Path(provider_id): Path<String>,
    Query(q): Query<ProviderRefreshQuery>,
) -> Result<Json<serde_json::Value>, ApiError> {
    run_provider_refresh(s, &provider_id, q).await
}

#[cfg(test)]
mod tests {
    use super::super::proxies::tests::create_test_state;
    use super::*;

    #[tokio::test]
    async fn background_provider_refresh_rejected_when_supervisor_is_closed() {
        let (state, _temp_dir) = create_test_state().await;
        state.shutdown_usage_worker().await.expect("clean shutdown");

        spawn_background_provider_refresh(state.clone(), "openai".to_string(), None);
        assert_eq!(state.supervisor().task_count(), 0);
    }

    #[tokio::test]
    async fn spawn_favicon_fetch_rejected_when_supervisor_is_closed() {
        let (state, _temp_dir) = create_test_state().await;
        state.shutdown_usage_worker().await.expect("clean shutdown");

        let pid = ProviderId::new("openai");
        spawn_favicon_fetch_if_needed(&state, &pid);
        assert_eq!(state.supervisor().task_count(), 0);
    }
}
