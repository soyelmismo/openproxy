//! Synchronization of proxy sources with the database.

use super::builtin::{BUILTIN_PROXY_SOURCES, BuiltinProxySourceDef};
use super::crud::upsert_scraped_proxies;
use super::models::{ProxySource, ScrapedProxy, SyncSummary};
use super::scrapers::{bytes_to_cow_str, fetch_bounded_bytes, parse_custom_proxy_line};
use super::sources::list_proxy_sources_raw;
use openproxy_adapters::upstream::UpstreamClient;
use openproxy_db::DbPool;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const DEFAULT_SYNC_COOLDOWN_SECS: u64 = 300;
const DEFAULT_MAX_FREE_PROXIES: usize = 5_000;
const UNKNOWN_PROXY_TTL_HOURS: i64 = 24;

static SYNC_ACTIVE: AtomicBool = AtomicBool::new(false);
static LAST_SYNC_EPOCH_SECS: AtomicU64 = AtomicU64::new(0);

struct SyncActiveGuard;

impl SyncActiveGuard {
    fn try_acquire() -> Option<Self> {
        SYNC_ACTIVE
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self)
    }
}

impl Drop for SyncActiveGuard {
    fn drop(&mut self) {
        SYNC_ACTIVE.store(false, Ordering::Release);
    }
}

fn now_epoch_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn sync_cooldown_secs() -> u64 {
    std::env::var("OPENPROXY_PROXIES_SYNC_COOLDOWN_SECS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(DEFAULT_SYNC_COOLDOWN_SECS)
}

fn max_free_proxies() -> usize {
    std::env::var("OPENPROXY_MAX_FREE_PROXIES")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(DEFAULT_MAX_FREE_PROXIES)
}

fn is_in_memory_db(db_pool: &DbPool) -> bool {
    let p = db_pool.path().as_os_str();
    p.is_empty() || p == ":memory:"
}

async fn fetch_custom_proxy_source_with_client(
    client: &Arc<UpstreamClient>,
    source_name: &str,
    url: &str,
    priority: i32,
) -> crate::error::Result<Vec<ScrapedProxy>> {
    super::validate_public_http_url(url).await.map_err(|e| {
        crate::error::CoreError::Internal(format!(
            "SSRF Block: Custom proxy source URL rejected: {e}"
        ))
    })?;

    let body_bytes = fetch_bounded_bytes(client, url, "Custom proxy source", &[]).await?;
    let text = bytes_to_cow_str(&body_bytes);
    let list = text
        .lines()
        .filter_map(|l| parse_custom_proxy_line(l, source_name, priority))
        .take(super::scrapers::MAX_PROXIES_PER_SOURCE)
        .collect();

    Ok(list)
}

pub async fn fetch_custom_proxy_source(
    source_name: &str,
    url: &str,
    priority: i32,
) -> crate::error::Result<Vec<ScrapedProxy>> {
    let client = UpstreamClient::new();
    fetch_custom_proxy_source_with_client(&client, source_name, url, priority).await
}

pub async fn test_proxy_source_url(url: &str) -> crate::error::Result<usize> {
    let list = fetch_custom_proxy_source("test", url, 0).await?;
    Ok(list.len())
}

async fn sync_single_source(
    client: Arc<UpstreamClient>,
    src: ProxySource,
) -> (Vec<ScrapedProxy>, Option<String>) {
    if !src.active {
        return (Vec::new(), None);
    }
    let (mut list, err) = if src.is_builtin {
        let Some(def) = BuiltinProxySourceDef::find_by_id(&src.id) else {
            return (Vec::new(), None);
        };
        match (def.sync_with_client)(client, def.url).await {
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
        match fetch_custom_proxy_source_with_client(&client, &src.name, &src.url, src.priority)
            .await
        {
            Ok(list) => (list, None),
            Err(e) => (
                Vec::new(),
                Some(format!(
                    "Custom proxy source '{}' sync failed: {}",
                    src.name, e
                )),
            ),
        }
    };
    for p in &mut list {
        p.priority = src.priority;
    }
    (list, err)
}

pub async fn sync_all_providers(db_pool: Arc<DbPool>) -> crate::error::Result<SyncSummary> {
    let in_memory = is_in_memory_db(&db_pool);
    if !in_memory {
        let cooldown = sync_cooldown_secs();
        let last = LAST_SYNC_EPOCH_SECS.load(Ordering::Acquire);
        if cooldown > 0 && last > 0 && now_epoch_secs().saturating_sub(last) < cooldown {
            return Ok(SyncSummary {
                fetched: 0,
                added: 0,
                errors: Vec::new(),
            });
        }
    }

    let Some(_active_guard) = SyncActiveGuard::try_acquire() else {
        return Ok(SyncSummary {
            fetched: 0,
            added: 0,
            errors: Vec::new(),
        });
    };

    let mut errors = Vec::new();
    let mut fetched = 0usize;
    let mut added = 0usize;

    let sources_res = db_pool
        .spawn_write(|w| {
            for def in BUILTIN_PROXY_SOURCES {
                let _ = w.execute(
                    "INSERT INTO proxy_sources (id, name, url, active, is_builtin) VALUES (?1, ?2, ?3, 1, 1) \
                     ON CONFLICT(id) DO UPDATE SET name = excluded.name, url = excluded.url, is_builtin = 1",
                    rusqlite::params![def.id, def.name, def.url],
                );
            }
            let _ = w.execute(
                "DELETE FROM proxy_sources WHERE id IN ('builtin_oneproxy', 'builtin_proxyscraper')",
                [],
            );
            let _ = super::sources::purge_inactive_sources_proxies(w);
            let before_count: i64 = w
                .query_row("SELECT COUNT(*) FROM free_proxies", [], |r| r.get(0))
                .unwrap_or(0);
            let sources = list_proxy_sources_raw(w)?;
            Ok((before_count, sources))
        })
        .await;

    if let Ok((before_count, mut custom_sources)) = sources_res {
        use futures::StreamExt;
        const MAX_CONCURRENT_SOURCE_SYNCS: usize = 4;
        custom_sources.sort_by(|a, b| {
            b.priority
                .cmp(&a.priority)
                .then_with(|| a.name.cmp(&b.name))
        });
        // Ephemeral client scoped strictly to this sync run (zero idle RSS).
        let client = UpstreamClient::new();
        let mut stream = futures::stream::iter(custom_sources)
            .map(|src| sync_single_source(Arc::clone(&client), src))
            .buffer_unordered(MAX_CONCURRENT_SOURCE_SYNCS);

        while let Some((list, err)) = stream.next().await {
            if let Some(e) = err {
                errors.push(e);
            }
            if list.is_empty() {
                continue;
            }
            fetched += list.len();
            db_pool
                .spawn_write(move |w| upsert_scraped_proxies(w, &list))
                .await?;
        }

        if fetched > 0 {
            if !in_memory {
                LAST_SYNC_EPOCH_SECS.store(now_epoch_secs(), Ordering::Release);
            }
            let max_rows = max_free_proxies();
            let after_count: i64 = db_pool
                .spawn_write(move |w| {
                    let _ = openproxy_db::free_proxies::prune_stale_and_excess_proxies(
                        w,
                        max_rows,
                        UNKNOWN_PROXY_TTL_HOURS,
                    );
                    Ok(
                        w.query_row("SELECT COUNT(*) FROM free_proxies", [], |row| row.get(0))
                            .unwrap_or(0),
                    )
                })
                .await?;
            added = after_count.saturating_sub(before_count) as usize;
        }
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
