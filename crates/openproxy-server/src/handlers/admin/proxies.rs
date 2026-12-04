use super::{ApiError, AppState, Arc, CoreError, Deserialize};
use crate::extractors::DbReader;
use axum::{
    Json,
    extract::{Path, Query, State},
};
use openproxy_adapters::upstream::is_private_or_reserved;

#[derive(Debug, Default, Deserialize)]
pub struct ListProxiesQuery {
    pub source: Option<String>,
    pub status: Option<String>,
    pub protocol: Option<String>,
    pub search: Option<String>,
    pub limit: Option<usize>,
    pub offset: Option<usize>,
}

#[derive(Debug, Deserialize)]
pub struct CreateCustomProxyInput {
    pub host: String,
    pub port: u16,
    pub r#type: String,
    pub country_code: Option<String>,
    pub username: Option<String>,
    pub password: Option<String>,
}

pub fn router() -> axum::Router<AppState> {
    axum::Router::new()
        .route(
            "/",
            axum::routing::get(list_proxies).post(create_custom_proxy),
        )
        .route("/summary", axum::routing::get(get_proxy_summary))
        .route("/sync", axum::routing::post(sync_proxies))
        .route("/test-all", axum::routing::post(test_all_proxies))
        .route(
            "/test-url",
            axum::routing::get(get_proxy_test_url).put(update_proxy_test_url),
        )
        .route(
            "/limit",
            axum::routing::get(get_proxy_pool_limit).put(update_proxy_pool_limit),
        )
        .route("/{id}/test", axum::routing::post(test_proxy))
        .route("/{id}", axum::routing::delete(delete_proxy))
}

pub async fn list_proxies(
    DbReader(r): DbReader,
    identity: super::auth::Identity,
    Query(query): Query<ListProxiesQuery>,
) -> Result<Json<Vec<openproxy_core::free_proxies::FreeProxy>>, ApiError> {
    // Rows carry proxy `username`/`password`; make the read attributable.
    super::auth::audit_secret_read(&identity, "proxy_credentials_list", "proxies:list");
    DbReader(r)
        .run(move |r| {
            let list = openproxy_core::free_proxies::list_proxies(
                r,
                query.source.as_deref(),
                query.status.as_deref(),
                query.protocol.as_deref(),
                query.search.as_deref(),
                query.limit,
                query.offset,
            )?;
            Ok(Json(list))
        })
        .await
}

pub async fn get_proxy_summary(
    DbReader(r): DbReader,
) -> Result<Json<openproxy_core::free_proxies::ProxySummary>, ApiError> {
    DbReader(r)
        .run(move |r| {
            let summary = openproxy_core::free_proxies::get_proxy_summary(r)?;
            Ok(Json(summary))
        })
        .await
}

pub async fn sync_proxies(
    State(s): State<AppState>,
) -> Result<Json<openproxy_core::free_proxies::SyncSummary>, ApiError> {
    let summary =
        openproxy_core::free_proxies::sync_all_providers_forced(Arc::clone(s.db_pool())).await?;
    Ok(Json(summary))
}

async fn validate_custom_proxy_input(body: &CreateCustomProxyInput) -> Result<(), ApiError> {
    let host_str = body.host.trim();
    let host_clean = host_str
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host_str);
    if host_clean.is_empty() || body.port == 0 {
        return Err(ApiError(CoreError::Validation(
            "host and port are required".into(),
        )));
    }
    if let Ok(ip) = host_clean.parse::<std::net::IpAddr>()
        && is_private_or_reserved(&ip)
    {
        return Err(ApiError(CoreError::Validation(format!(
            "host '{host_str}' resolves to a private/reserved IP and is not allowed"
        ))));
    }

    let addrs = tokio::net::lookup_host((host_clean, body.port))
        .await
        .map_err(|e| {
            ApiError(CoreError::Validation(format!(
                "failed to resolve host '{host_str}': {e}"
            )))
        })?;

    for addr in addrs {
        if is_private_or_reserved(&addr.ip()) {
            return Err(ApiError(CoreError::Validation(format!(
                "host '{host_str}' resolves to a private/reserved IP and is not allowed"
            ))));
        }
    }

    Ok(())
}

pub async fn create_custom_proxy(
    State(s): State<AppState>,
    Json(body): Json<CreateCustomProxyInput>,
) -> Result<Json<openproxy_core::free_proxies::FreeProxy>, ApiError> {
    validate_custom_proxy_input(&body).await?;

    let conn_arc = s.db_pool().writer_arc();
    let host = body.host.trim().to_string();
    let r#type = body.r#type.trim().to_string();
    let country_code = body
        .country_code
        .as_deref()
        .map(str::trim)
        .map(String::from);
    let username = body.username.filter(|u| !u.is_empty());
    let password = if username.is_none() && body.password.as_deref() == Some("") {
        None
    } else {
        body.password
    };
    let port = body.port;

    let p = tokio::task::spawn_blocking(move || {
        let guard = conn_arc
            .try_lock_arc_for(std::time::Duration::from_secs(5))
            .ok_or_else(|| {
                openproxy_types::CoreError::Internal("writer lock timeout (5s)".into())
            })?;
        openproxy_core::free_proxies::add_custom_proxy(
            &guard,
            &host,
            port,
            &r#type,
            country_code.as_deref(),
            username.as_deref(),
            password.as_deref(),
        )
    })
    .await
    .map_err(|e| {
        ApiError(openproxy_types::CoreError::Internal(format!(
            "writer spawn failed: {e}"
        )))
    })?
    .map_err(ApiError)?;

    Ok(Json(p))
}

pub async fn test_proxy(
    State(s): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<openproxy_core::free_proxies::FreeProxy>, ApiError> {
    let p = openproxy_core::free_proxies::test_single_proxy(Arc::clone(s.db_pool()), &id).await?;
    Ok(Json(p))
}

pub async fn test_all_proxies(
    State(s): State<AppState>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let supervisor = Arc::clone(s.supervisor());
    let pool = Arc::clone(s.db_pool());
    let admitted = supervisor.spawn_cancellable_one_shot("test_all_proxies", async move {
        openproxy_core::free_proxies::test_all_proxies(pool).await;
    });
    if !admitted {
        return Err(ApiError(CoreError::ServiceUnavailable(
            "supervisor is closed; rejecting test_all_proxies".into(),
        )));
    }
    Ok(Json(serde_json::json!({ "status": "started" })))
}

crate::admin_entity_action_handler! {
    pub async fn delete_proxy(
        DbWriter(w): DbWriter,
        Path(id): Path<String>,
    ) -> Result<Json<serde_json::Value>, ApiError> {
        openproxy_core::free_proxies::delete_proxy(w, &id)?;
        Ok(Json(serde_json::json!({ "status": "deleted" })))
    }
}

pub async fn get_proxy_test_url(
    DbReader(r): DbReader,
) -> Result<Json<serde_json::Value>, ApiError> {
    DbReader(r)
        .run(move |r| {
            let url = openproxy_db::app_config::load_proxy_test_url(r)?;
            Ok(Json(serde_json::json!({ "proxy_test_url": url })))
        })
        .await
}

#[derive(serde::Deserialize)]
pub struct UpdateProxyTestUrlInput {
    pub proxy_test_url: String,
}

pub async fn update_proxy_test_url(
    State(s): State<AppState>,
    Json(body): Json<UpdateProxyTestUrlInput>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let url = body.proxy_test_url.trim();
    if url.is_empty() {
        return Err(ApiError(CoreError::Validation(
            "url cannot be empty".into(),
        )));
    }

    // Security (audit H-2): the probe target is validated on SAVE and, since
    // a restored backup can carry a planted `app_config`, RE-VALIDATED at
    // every use by the tester. Both paths share this validator so they can
    // never drift apart.
    openproxy_core::free_proxies::validate_public_http_url(url)
        .await
        .map_err(|reason| ApiError(CoreError::Validation(reason)))?;

    let conn_arc = s.db_pool().writer_arc();
    let url_str = url.to_string();
    tokio::task::spawn_blocking(move || {
        let guard = conn_arc
            .try_lock_arc_for(std::time::Duration::from_secs(5))
            .ok_or_else(|| {
                openproxy_types::CoreError::Internal("writer lock timeout (5s)".into())
            })?;
        openproxy_db::app_config::save_proxy_test_url(&guard, &url_str)
    })
    .await
    .map_err(|e| {
        ApiError(openproxy_types::CoreError::Internal(format!(
            "writer spawn failed: {e}"
        )))
    })?
    .map_err(ApiError)?;

    Ok(Json(serde_json::json!({ "proxy_test_url": url })))
}

pub async fn get_proxy_pool_limit(
    DbReader(r): DbReader,
) -> Result<Json<serde_json::Value>, ApiError> {
    DbReader(r)
        .run(move |r| {
            let max_free_proxies = openproxy_db::app_config::load_max_free_proxies(r)?;
            Ok(Json(
                serde_json::json!({ "max_free_proxies": max_free_proxies }),
            ))
        })
        .await
}

#[derive(serde::Deserialize)]
pub struct UpdateProxyPoolLimitInput {
    pub max_free_proxies: usize,
}

pub async fn update_proxy_pool_limit(
    State(s): State<AppState>,
    Json(body): Json<UpdateProxyPoolLimitInput>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let min = openproxy_db::app_config::MAX_FREE_PROXIES_MIN;
    let max = openproxy_db::app_config::MAX_FREE_PROXIES_MAX;
    if !(min..=max).contains(&body.max_free_proxies) {
        return Err(ApiError(CoreError::Validation(format!(
            "max_free_proxies must be between {min} and {max}"
        ))));
    }
    let value = body.max_free_proxies;
    s.db_pool()
        .spawn_write(move |w| {
            let tx = w.transaction().map_err(openproxy_db::error::map_db_error)?;
            openproxy_db::app_config::save_max_free_proxies(&tx, value)?;
            openproxy_db::free_proxies::prune_stale_and_excess_proxies(&tx, value, 24)?;
            tx.commit().map_err(openproxy_db::error::map_db_error)?;
            Ok(())
        })
        .await?;
    Ok(Json(serde_json::json!({ "max_free_proxies": value })))
}

#[cfg(test)]
#[path = "../../../tests/unit/handlers__admin__proxies.rs"]
pub(super) mod tests;
