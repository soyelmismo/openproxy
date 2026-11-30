//! Upstream HTTP fetching, one-shot triggers, and periodic sync scheduler.

use super::enrich::enrich_models_from_sync;
use super::provider_map::MODELS_DEV_URL;
use super::upsert::upsert_models_dev;
use crate::error::{CoreError, Result};
use openproxy_adapters::upstream::{
    CancellationToken, TimeoutProfile, UpstreamClient, UpstreamRequest,
};
use std::sync::Arc;

async fn handle_fetch_attempt_error(
    attempt: u32,
    max_retries: u32,
    backoff: &mut std::time::Duration,
    e: CoreError,
    cancel: &CancellationToken,
) -> Result<()> {
    if cancel.is_cancelled() || attempt == max_retries {
        tracing::warn!(attempt, error = %e, "models.dev fetch failed after all retries");
        Err(e)
    } else {
        tracing::warn!(
            attempt,
            next_backoff_ms = backoff.as_millis() as u64,
            error = %e,
            "models.dev fetch failed; retrying"
        );
        tokio::select! {
            biased;
            () = cancel.cancelled() => {
                return Err(CoreError::Cancelled(
                    openproxy_types::CancelReason::ClientDisconnected,
                ));
            }
            () = tokio::time::sleep(*backoff) => {}
        }
        *backoff *= 2;
        Ok(())
    }
}

/// Fetch raw JSON bytes from models.dev, with retries.
pub async fn fetch_models_dev(upstream: &Arc<UpstreamClient>) -> Result<bytes::Bytes> {
    let cancel = CancellationToken::new();
    fetch_models_dev_cancellable(upstream, &cancel).await
}

pub async fn fetch_models_dev_cancellable(
    upstream: &Arc<UpstreamClient>,
    cancel: &CancellationToken,
) -> Result<bytes::Bytes> {
    const MAX_RETRIES: u32 = 3;
    let mut backoff = std::time::Duration::from_secs(2);
    for attempt in 1..=MAX_RETRIES {
        if cancel.is_cancelled() {
            return Err(CoreError::Cancelled(
                openproxy_types::CancelReason::ClientDisconnected,
            ));
        }
        match fetch_models_dev_once(upstream, cancel).await {
            Ok(bytes) => {
                if attempt > 1 {
                    tracing::info!(attempt, "models.dev fetch succeeded after retry");
                }
                return Ok(bytes);
            }
            Err(e) => {
                handle_fetch_attempt_error(attempt, MAX_RETRIES, &mut backoff, e, cancel).await?;
            }
        }
    }
    Err(CoreError::UpstreamConnection(
        "models.dev fetch: retry loop exhausted".into(),
    ))
}

fn map_fetch_upstream_error(
    e: openproxy_adapters::upstream::UpstreamError,
    ctx: &str,
) -> CoreError {
    if matches!(e, openproxy_adapters::upstream::UpstreamError::Cancel) {
        CoreError::Cancelled(openproxy_types::CancelReason::ClientDisconnected)
    } else {
        CoreError::UpstreamConnection(format!("{ctx}: {e}"))
    }
}

/// One fetch attempt against models.dev.
async fn fetch_models_dev_once(
    upstream: &Arc<UpstreamClient>,
    cancel: &CancellationToken,
) -> Result<bytes::Bytes> {
    let req = UpstreamRequest::get(MODELS_DEV_URL);
    let response = upstream
        .call(req, TimeoutProfile::ModelDiscovery, cancel.clone())
        .await
        .map_err(|e| map_fetch_upstream_error(e, "models.dev fetch"))?;

    let status = response.status;
    let body = response
        .collect()
        .await
        .map_err(|e| map_fetch_upstream_error(e, "models.dev body read"))?;

    if !status.is_success() {
        let text = String::from_utf8_lossy(&body);
        return Err(CoreError::upstream(
            status.as_u16(),
            "models.dev",
            "<sync>",
            text.to_string(),
        ));
    }

    Ok(body)
}

type PayloadDigest = (usize, u64, u64);

static LAST_SYNC_PAYLOAD: parking_lot::Mutex<Option<(std::path::PathBuf, PayloadDigest)>> =
    parking_lot::Mutex::new(None);

/// Compute a fast 128-bit content digest (length + FNV-1a + SipHash) to skip
/// re-parsing and SQLite transactions when models.dev returns an identical payload.
fn payload_digest(body: &[u8]) -> PayloadDigest {
    use std::hash::{DefaultHasher, Hash, Hasher};

    let mut fnv: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in body {
        fnv ^= u64::from(b);
        fnv = fnv.wrapping_mul(0x0100_0000_01b3);
    }
    let mut sip = DefaultHasher::new();
    body.hash(&mut sip);
    (body.len(), fnv, sip.finish())
}

fn process_models_dev_sync_payload(db_pool: &openproxy_db::DbPool, body: bytes::Bytes) -> usize {
    let db_path = db_pool.path().to_path_buf();
    let digest = payload_digest(&body);
    {
        let guard = LAST_SYNC_PAYLOAD.lock();
        if let Some((last_path, last_digest)) = guard.as_ref()
            && *last_path == db_path
            && *last_digest == digest
        {
            drop(guard);
            drop(body);
            tracing::debug!("models.dev sync: payload unchanged since last sync, skipping");
            crate::discovery_scheduler::runner::trim_allocator();
            return 0;
        }
    }

    let mut upsert_ok = false;
    let count = {
        let conn = db_pool.writer();
        match upsert_models_dev(&body, &conn) {
            Ok(n) => {
                upsert_ok = true;
                tracing::info!("models.dev sync: {} rows upserted", n);
                n
            }
            Err(e) => {
                tracing::warn!(error = %e, "models.dev sync upsert failed");
                0
            }
        }
    };
    drop(body);

    if upsert_ok {
        *LAST_SYNC_PAYLOAD.lock() = Some((db_path, digest));
    }

    if count > 0 {
        let conn = db_pool.writer();
        match enrich_models_from_sync(&conn) {
            Ok(n) => tracing::info!("models.dev sync: enriched {} model rows", n),
            Err(e) => tracing::warn!(error = %e, "models.dev sync enrich failed"),
        }
    }
    crate::discovery_scheduler::runner::trim_allocator();
    count
}

async fn run_single_sync_iteration(
    db_pool: &Arc<openproxy_db::DbPool>,
    upstream_client: &Arc<UpstreamClient>,
    cancel: &CancellationToken,
) {
    tracing::info!("models.dev sync: starting");

    let body = match fetch_models_dev_cancellable(upstream_client, cancel).await {
        Ok(b) => b,
        Err(e) => {
            tracing::warn!(error = %e, "models.dev sync fetch failed");
            return;
        }
    };

    let db_pool_clone = Arc::clone(db_pool);
    let count =
        tokio::task::spawn_blocking(move || process_models_dev_sync_payload(&db_pool_clone, body))
            .await
            .unwrap_or(0);

    if count > 0 {
        tracing::info!("models.dev sync: complete");
    }
}

pub async fn start_sync_scheduler(
    db_pool: std::sync::Arc<openproxy_db::DbPool>,
    upstream_client: Arc<UpstreamClient>,
    check_interval_secs: u64,
) {
    let cancel = CancellationToken::new();
    run_sync_scheduler(db_pool, upstream_client, check_interval_secs, cancel).await;
}

pub async fn run_sync_scheduler(
    db_pool: std::sync::Arc<openproxy_db::DbPool>,
    upstream_client: Arc<UpstreamClient>,
    check_interval_secs: u64,
    cancel: CancellationToken,
) {
    if cancel.is_cancelled() {
        return;
    }

    let interval_secs = check_interval_secs.max(1);
    let mut tick = tokio::time::interval(std::time::Duration::from_secs(interval_secs));

    loop {
        tokio::select! {
            biased;
            () = cancel.cancelled() => return,
            _ = tick.tick() => {},
        }

        if cancel.is_cancelled() {
            return;
        }

        run_single_sync_iteration(&db_pool, &upstream_client, &cancel).await;

        if cancel.is_cancelled() {
            return;
        }
    }
}

/// One-shot sync + enrich + auto-combo for the admin handler.
pub async fn run_one_shot(
    db_pool: std::sync::Arc<openproxy_db::DbPool>,
    upstream_client: Arc<UpstreamClient>,
) -> Result<String> {
    let body = fetch_models_dev(&upstream_client).await?;

    let res = tokio::task::spawn_blocking(move || -> Result<(usize, usize, usize, usize)> {
        let out = (|| -> Result<(usize, usize, usize, usize)> {
            let count = {
                let conn = db_pool.writer();
                upsert_models_dev(&body, &conn)?
            };
            drop(body);
            if count == 0 {
                return Ok((0, 0, 0, 0));
            }

            let enriched = {
                let conn = db_pool.writer();
                enrich_models_from_sync(&conn)?
            };

            let repriced = {
                let conn = db_pool.writer();
                openproxy_db::cost::backfill_usage_pricing(&conn)?
            };

            Ok((count, enriched, 0, repriced))
        })();
        crate::discovery_scheduler::runner::trim_allocator();
        out
    })
    .await
    .map_err(|e| openproxy_types::error::CoreError::Internal(e.to_string()))??;

    let (count, enriched, _, repriced) = res;
    if count == 0 {
        return Ok("No new models.dev data".into());
    }

    Ok(format!(
        "Synced {count} models, enriched {enriched} model rows, re-priced {repriced} usage rows"
    ))
}
