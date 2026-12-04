use super::{ApiError, Arc, CoreError};
use crate::extractors::{DbReader, DbWriter};
use axum::{Json, extract::Path};
use openproxy_core::free_proxies::{
    CreateProxySourceInput, ProxySource, UpdateProxySourceInput, create_proxy_source,
    delete_proxy_source, get_proxy_source, list_proxy_sources, test_proxy_source_url,
    update_proxy_source,
};

pub fn router() -> axum::Router<crate::state::AppState> {
    axum::Router::new()
        .route("/", axum::routing::get(list_sources).post(create_source))
        .route("/test", axum::routing::post(test_source_url))
        .route("/reorder", axum::routing::post(reorder_proxy_sources))
        .route("/{id}/test", axum::routing::post(test_source_by_id))
        .route(
            "/{id}",
            axum::routing::put(update_source).delete(delete_source),
        )
}

pub async fn list_sources(DbReader(r): DbReader) -> Result<Json<Vec<ProxySource>>, ApiError> {
    DbReader(r)
        .run(move |r| {
            let list = list_proxy_sources(r)?;
            Ok(Json(list))
        })
        .await
}

fn validate_create_source_input(body: &CreateProxySourceInput) -> Result<(), ApiError> {
    if body.name.trim().is_empty() || body.url.trim().is_empty() {
        return Err(ApiError(CoreError::Validation(
            "name and url are required".into(),
        )));
    }
    Ok(())
}

fn spawn_source_sync_and_test(state: &crate::state::AppState) {
    let supervisor = Arc::clone(state.supervisor());
    let pool = Arc::clone(state.db_pool());
    let admitted = supervisor.spawn_cancellable_one_shot("source_sync_and_test", async move {
        match openproxy_core::free_proxies::sync_all_providers_forced(Arc::clone(&pool)).await {
            Ok(summary) => {
                if summary.added > 0 || summary.fetched > 0 {
                    openproxy_core::free_proxies::test_all_proxies(pool).await;
                }
            }
            Err(e) => {
                tracing::warn!("failed to sync proxy sources: {e}");
            }
        }
    });
    if !admitted {
        tracing::warn!("supervisor is closed; rejecting proxy source sync and test followup");
    }
}

pub async fn create_source(
    axum::extract::State(state): axum::extract::State<crate::state::AppState>,
    DbWriter(w): DbWriter,
    Json(body): Json<CreateProxySourceInput>,
) -> Result<Json<ProxySource>, ApiError> {
    validate_create_source_input(&body)?;
    let src = DbWriter(w)
        .run(move |w| Ok(create_proxy_source(w, &body)?))
        .await?;
    spawn_source_sync_and_test(&state);
    Ok(Json(src))
}

fn should_sync_source_update(prev: Option<&ProxySource>, updated: &ProxySource) -> bool {
    prev.map_or(updated.active, |old| {
        (!old.active && updated.active)
            || old.url != updated.url
            || (updated.active
                && !updated.is_builtin
                && old.default_protocol != updated.default_protocol)
    })
}

pub async fn update_source(
    axum::extract::State(state): axum::extract::State<crate::state::AppState>,
    DbWriter(w): DbWriter,
    Path(id): Path<String>,
    Json(body): Json<UpdateProxySourceInput>,
) -> Result<Json<ProxySource>, ApiError> {
    let (updated, should_sync) = DbWriter(w)
        .run(move |w| {
            let prev = get_proxy_source(w, &id)?;
            let updated = update_proxy_source(w, &id, body)?;
            let should_sync = should_sync_source_update(prev.as_ref(), &updated);
            Ok((updated, should_sync))
        })
        .await?;
    if should_sync {
        spawn_source_sync_and_test(&state);
    }
    Ok(Json(updated))
}

fn validate_source_deletion(conn: &rusqlite::Connection, id: &str) -> Result<(), ApiError> {
    let Some(source) = get_proxy_source(conn, id)? else {
        return Err(ApiError(CoreError::Validation(format!(
            "proxy source '{id}' not found"
        ))));
    };

    if source.is_builtin {
        return Err(ApiError(CoreError::Validation(
            "Cannot delete built-in proxy sources".into(),
        )));
    }
    Ok(())
}

pub async fn delete_source(
    DbWriter(w): DbWriter,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    DbWriter(w)
        .run(move |w| {
            validate_source_deletion(w, &id)?;
            if !delete_proxy_source(w, &id)? {
                return Err(ApiError(CoreError::Validation(format!(
                    "proxy source '{id}' not found"
                ))));
            }
            Ok(Json(serde_json::json!({ "id": id, "deleted": true })))
        })
        .await
}

#[derive(serde::Deserialize)]
pub struct TestSourceInput {
    pub url: Option<String>,
    pub default_protocol: Option<String>,
}

pub async fn test_source_by_id(
    DbReader(r): DbReader,
    Path(id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let source_id = id.clone();
    let (url, default_protocol) = DbReader(r)
        .run(move |r| {
            let src = get_proxy_source(r, &source_id)?.ok_or_else(|| {
                CoreError::Validation(format!("proxy source '{source_id}' not found"))
            })?;
            Ok::<_, ApiError>((src.url, src.default_protocol))
        })
        .await?;
    let count = test_proxy_source_url(&url, default_protocol.as_deref()).await?;
    Ok(Json(serde_json::json!({
        "id": id,
        "url": url,
        "proxy_count": count
    })))
}

pub async fn test_source_url(
    Json(body): Json<TestSourceInput>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let url = body.url.as_deref().unwrap_or("").trim();
    let default_protocol = match body
        .default_protocol
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        None => None,
        Some(value) => Some(
            openproxy_types::proxy_endpoint::canonical_scheme(value).ok_or_else(|| {
                ApiError(CoreError::Validation(
                    "default_protocol must be http, https, socks4 or socks5".into(),
                ))
            })?,
        ),
    };
    if url.is_empty() {
        return Err(ApiError(CoreError::Validation("url is required".into())));
    }
    let count = test_proxy_source_url(url, default_protocol).await?;
    Ok(Json(serde_json::json!({
        "url": url,
        "proxy_count": count
    })))
}

#[derive(serde::Deserialize)]
pub struct ReorderProxySourcesInput {
    pub ids: Vec<String>,
}

pub async fn reorder_proxy_sources(
    DbWriter(w): DbWriter,
    Json(body): Json<ReorderProxySourcesInput>,
) -> Result<Json<serde_json::Value>, ApiError> {
    DbWriter(w)
        .run(move |w| {
            openproxy_core::free_proxies::reorder_proxy_sources(w, &body.ids)?;
            Ok(Json(serde_json::json!({ "reordered": true })))
        })
        .await
}

#[cfg(test)]
#[path = "../../../tests/unit/handlers__admin__proxy_sources.rs"]
mod tests;
