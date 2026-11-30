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
    use openproxy_adapters::upstream::is_private_or_reserved;

    // Mitigación SSRF
    let uri: http::Uri = url.parse().map_err(|e| {
        crate::error::CoreError::Internal(format!("Invalid URL for custom proxy source: {e}"))
    })?;

    match uri.scheme_str() {
        Some("http" | "https") => {}
        _ => {
            return Err(crate::error::CoreError::Internal(
                "Custom proxy source URL scheme must be http or https".to_string(),
            ));
        }
    }

    let host = uri.host().ok_or_else(|| {
        crate::error::CoreError::Internal("Custom proxy source URL missing host".to_string())
    })?;

    let unbracketed = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = unbracketed.parse::<std::net::IpAddr>() {
        let canonical = ip.to_canonical();
        if is_private_or_reserved(&canonical) || canonical.is_multicast() {
            return Err(crate::error::CoreError::Internal(
                "SSRF Block: Custom proxy source host resolves to a private or reserved IP"
                    .to_string(),
            ));
        }
    } else if let Ok(addrs) = tokio::net::lookup_host((unbracketed, 0)).await {
        let mut saw_any = false;
        for addr in addrs {
            saw_any = true;
            let canonical = addr.ip().to_canonical();
            if is_private_or_reserved(&canonical) || canonical.is_multicast() {
                return Err(crate::error::CoreError::Internal(
                    "SSRF Block: Custom proxy source host resolves to a private or reserved IP"
                        .to_string(),
                ));
            }
        }
        if !saw_any {
            return Err(crate::error::CoreError::Internal(
                "Failed to resolve host for custom proxy source (empty DNS response)".to_string(),
            ));
        }
    } else {
        return Err(crate::error::CoreError::Internal(
            "Failed to resolve host for custom proxy source".to_string(),
        ));
    }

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
mod tests {
    use super::*;
    use crate::free_proxies::scrapers::{MAX_FEED_BYTES, MAX_PROXIES_PER_SOURCE};
    use httpmock::prelude::*;

    #[tokio::test]
    async fn json_scraper_rejects_oversized_feed() {
        let server = MockServer::start();
        let oversized = "x".repeat(MAX_FEED_BYTES + 1);
        server.mock(|when, then| {
            when.method(GET).path("/big.json");
            then.status(200).body(oversized);
        });

        let url = format!("{}/big.json", server.base_url());
        let err = crate::free_proxies::scrapers::sync_proxifly(&url)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("feed exceeds"),
            "expected bounded feed error, got: {err}"
        );
    }

    #[tokio::test]
    async fn geonode_scraper_rejects_oversized_feed() {
        let server = MockServer::start();
        let oversized = "x".repeat(MAX_FEED_BYTES + 1);
        server.mock(|when, then| {
            when.method(GET).path("/geonode");
            then.status(200).body(oversized);
        });

        let url = format!("{}/geonode", server.base_url());
        let err = crate::free_proxies::scrapers::sync_geonode(&url)
            .await
            .unwrap_err();
        assert!(
            err.to_string().contains("feed exceeds"),
            "expected bounded feed error, got: {err}"
        );
    }

    #[test]
    fn custom_proxy_line_parsing_respects_source_cap() {
        let lines = (0..(MAX_PROXIES_PER_SOURCE + 5))
            .map(|i| {
                let b3 = (i / 250) % 250;
                let b4 = (i % 250) + 1;
                format!("198.51.{b3}.{b4}:8080")
            })
            .collect::<Vec<_>>()
            .join("\n");
        let count = lines
            .lines()
            .filter_map(|l| parse_custom_proxy_line(l, "cap_test", 0))
            .take(MAX_PROXIES_PER_SOURCE)
            .count();
        assert_eq!(count, MAX_PROXIES_PER_SOURCE);
    }

    #[tokio::test]
    async fn fetch_bounded_bytes_enforces_exact_boundary_headers_and_status() {
        let server = MockServer::start();

        let exact_body = vec![b'a'; MAX_FEED_BYTES];
        let exact_mock = server.mock(|when, then| {
            when.method(GET)
                .path("/exact")
                .header("accept", "application/json")
                .header("user-agent", "OpenProxyTest/1.0");
            then.status(200).body(exact_body.clone());
        });

        server.mock(|when, then| {
            when.method(GET).path("/overflow");
            then.status(200).body(vec![b'b'; MAX_FEED_BYTES + 1]);
        });

        server.mock(|when, then| {
            when.method(GET).path("/err502");
            then.status(502).body("bad gateway");
        });

        let headers = [
            (
                http::header::ACCEPT,
                http::HeaderValue::from_static("application/json"),
            ),
            (
                http::header::USER_AGENT,
                http::HeaderValue::from_static("OpenProxyTest/1.0"),
            ),
        ];

        // Exact boundary (MAX_FEED_BYTES) succeeds and forwards extra_headers.
        let bytes = crate::free_proxies::scrapers::fetch_bounded_bytes(
            &format!("{}/exact", server.base_url()),
            "BoundaryTest",
            &headers,
        )
        .await
        .expect("exact MAX_FEED_BYTES must succeed");
        assert_eq!(bytes.len(), MAX_FEED_BYTES);
        exact_mock.assert();

        // MAX_FEED_BYTES + 1 is rejected with "feed exceeds".
        let err_over = crate::free_proxies::scrapers::fetch_bounded_bytes(
            &format!("{}/overflow", server.base_url()),
            "BoundaryTest",
            &[],
        )
        .await
        .unwrap_err();
        assert!(
            err_over.to_string().contains("feed exceeds"),
            "expected feed exceeds error, got: {err_over}"
        );

        // Non-200 status is rejected with "{label} HTTP status: 502 ...".
        let err_status = crate::free_proxies::scrapers::fetch_bounded_bytes(
            &format!("{}/err502", server.base_url()),
            "BoundaryTest",
            &[],
        )
        .await
        .unwrap_err();
        assert!(
            err_status
                .to_string()
                .contains("BoundaryTest HTTP status: 502"),
            "expected formatted status error, got: {err_status}"
        );
    }
}
