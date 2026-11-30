//! Synchronization of proxy sources with the database.

use super::builtin::{BUILTIN_PROXY_SOURCES, BuiltinProxySourceDef};
use super::crud::upsert_scraped_proxies;
use super::models::{ProxySource, ScrapedProxy, SyncSummary};
use super::scrapers::parse_custom_proxy_line;
use super::sources::list_proxy_sources;
use openproxy_db::DbPool;
use std::sync::Arc;

pub async fn fetch_custom_proxy_source(
    source_name: &str,
    url: &str,
    priority: i32,
) -> crate::error::Result<Vec<ScrapedProxy>> {
    super::validate_public_http_url(url).await.map_err(|e| {
        crate::error::CoreError::Internal(format!(
            "SSRF Block: Custom proxy source URL rejected: {e}"
        ))
    })?;

    let body_bytes = super::scrapers::fetch_bounded_bytes(url, "Custom proxy source", &[]).await?;
    let text = String::from_utf8_lossy(&body_bytes);
    let list = text
        .lines()
        .filter_map(|l| parse_custom_proxy_line(l, source_name, priority))
        .take(super::scrapers::MAX_PROXIES_PER_SOURCE)
        .collect();

    Ok(list)
}

pub async fn test_proxy_source_url(url: &str) -> crate::error::Result<usize> {
    let list = fetch_custom_proxy_source("test", url, 0).await?;
    Ok(list.len())
}

async fn sync_single_source(src: ProxySource) -> (Vec<ScrapedProxy>, Option<String>) {
    if !src.active {
        return (Vec::new(), None);
    }
    if src.is_builtin {
        let Some(def) = BuiltinProxySourceDef::find_by_id(&src.id) else {
            return (Vec::new(), None);
        };
        match (def.sync_fn)(def.url).await {
            Ok(list) => (list, None),
            Err(e) => (
                Vec::new(),
                Some(format!(
                    "Built-in proxy source '{}' sync failed: {}",
                    src.name, e
                )),
            ),
        }
    } else {
        match fetch_custom_proxy_source(&src.name, &src.url, src.priority).await {
            Ok(list) => (list, None),
            Err(e) => (
                Vec::new(),
                Some(format!(
                    "Custom proxy source '{}' sync failed: {}",
                    src.name, e
                )),
            ),
        }
    }
}

pub async fn sync_all_providers(db_pool: Arc<DbPool>) -> crate::error::Result<SyncSummary> {
    let mut errors = Vec::new();
    let mut fetched = 0;
    let mut scraped = Vec::new();

    let pool_for_sources = Arc::clone(&db_pool);
    let sources_res = tokio::task::spawn_blocking(move || -> crate::error::Result<_> {
        let w = pool_for_sources.writer();
        for def in BUILTIN_PROXY_SOURCES {
            let _ = w.execute(
                "INSERT INTO proxy_sources (id, name, url, active, is_builtin) VALUES (?1, ?2, ?3, 1, 1) \
                 ON CONFLICT(id) DO UPDATE SET name = excluded.name, url = excluded.url, is_builtin = 1",
                rusqlite::params![def.id, def.name, def.url],
            );
        }
        let _ = w.execute(
            "DELETE FROM proxy_sources WHERE id = 'builtin_oneproxy'",
            [],
        );
        let _ = super::sources::purge_inactive_sources_proxies(&w);
        list_proxy_sources(&w)
    })
    .await;

    if let Ok(Ok(custom_sources)) = sources_res {
        use futures::StreamExt;
        const MAX_CONCURRENT_SOURCE_SYNCS: usize = 4;
        let results = futures::stream::iter(custom_sources)
            .map(sync_single_source)
            .buffer_unordered(MAX_CONCURRENT_SOURCE_SYNCS)
            .collect::<Vec<_>>()
            .await;
        for (mut list, err) in results {
            if let Some(e) = err {
                errors.push(e);
            }
            fetched += list.len();
            scraped.append(&mut list);
        }
    }

    let mut added = 0;
    if !scraped.is_empty() {
        let (before_count, after_count) =
            tokio::task::spawn_blocking(move || -> Result<(i64, i64), crate::error::CoreError> {
                let mut w = db_pool.writer();
                let before: i64 = w
                    .query_row("SELECT COUNT(*) FROM free_proxies", [], |r| r.get(0))
                    .unwrap_or(0);

                upsert_scraped_proxies(&mut w, &scraped)?;

                let after: i64 = w
                    .query_row("SELECT COUNT(*) FROM free_proxies", [], |r| r.get(0))
                    .unwrap_or(0);
                Ok((before, after))
            })
            .await
            .map_err(|e| crate::error::CoreError::Internal(e.to_string()))??;

        added = (after_count - before_count) as usize;
    }

    Ok(SyncSummary {
        fetched,
        added,
        errors,
    })
}

#[cfg(test)]
#[path = "../../tests/unit/free_proxies__sync.rs"]
mod tests;
