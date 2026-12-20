//! Periodic SQLite usage pruning and incremental/full vacuum helpers.

use parking_lot::RwLock;
use std::sync::Arc;

pub(crate) fn prune_usage_and_dead_proxies(
    prune_pool: &Arc<openproxy_db::DbPool>,
    retention_days: u32,
    daily_rollup_retention_days: u32,
) {
    let mut pruned_any = false;
    if retention_days > 0 {
        if let Some(w) = prune_pool.try_writer_for(std::time::Duration::from_secs(5)) {
            match openproxy_core::usage::prune_expired_usage_rows(&w, i64::from(retention_days)) {
                Ok(deleted) if deleted > 0 => {
                    pruned_any = true;
                    tracing::info!(
                        deleted,
                        retention_days,
                        "rolled up and pruned expired usage records"
                    );
                }
                Ok(_) => {}
                Err(e) => {
                    tracing::warn!(error = %e, "usage rollup & prune failed");
                }
            }
        } else {
            tracing::warn!("prune_usage_and_dead_proxies: writer lock contention, skipping tick");
            return;
        }
    }
    if daily_rollup_retention_days > 0 {
        if let Some(w) = prune_pool.try_writer_for(std::time::Duration::from_secs(5)) {
            match openproxy_db::usage_rollups::compact_daily_to_monthly(
                &w,
                i64::from(daily_rollup_retention_days),
            ) {
                Ok(report) if report.compacted_daily_rows > 0 => {
                    pruned_any = true;
                    tracing::info!(
                        compacted_daily_rows = report.compacted_daily_rows,
                        upserted_monthly_buckets = report.upserted_monthly_buckets,
                        daily_rollup_retention_days,
                        "compacted expired daily usage rollups into monthly tier"
                    );
                }
                Ok(_) => {}
                Err(e) => {
                    tracing::warn!(error = %e, "daily-to-monthly rollup compaction failed");
                }
            }
        } else {
            tracing::warn!(
                "prune_usage_and_dead_proxies: writer lock contention, skipping monthly compaction"
            );
        }
    }
    if pruned_any {
        if let Some(w) = prune_pool.try_writer_for(std::time::Duration::from_secs(5)) {
            let _ = w.pragma_update(None, "auto_vacuum", "INCREMENTAL");
            let free_pages: i64 = w
                .query_row("PRAGMA freelist_count;", [], |r| r.get(0))
                .unwrap_or(0);
            if free_pages > 0 {
                let pages = free_pages.min(5000);
                if let Err(e) = w.pragma_update(None, "incremental_vacuum", pages) {
                    tracing::warn!(error = %e, pages, "post-prune incremental_vacuum failed");
                } else {
                    let _ = w.pragma_update(None, "wal_checkpoint", "PASSIVE");
                    tracing::info!(pages, free_pages, "reclaimed freelist pages after usage prune");
                }
            }
        }
    }
    if let Some(w) = prune_pool.try_writer_for(std::time::Duration::from_secs(5)) {
        let max_rows = openproxy_db::app_config::load_max_free_proxies(&w)
            .unwrap_or(openproxy_db::app_config::MAX_FREE_PROXIES_DEFAULT);
        let _ = openproxy_db::free_proxies::prune_stale_and_excess_proxies(&w, max_rows, 24);
    } else {
        tracing::warn!(
            "prune_usage_and_dead_proxies: writer lock contention, skipping dead-proxy prune"
        );
    }
    // W1 retention: notifications older than 1 day are deleted only when
    // they are archived or read — unread active rows are never touched.
    // Runs on the same hourly maintenance tick as usage pruning.
    if let Some(w) = prune_pool.try_writer_for(std::time::Duration::from_secs(5)) {
        match openproxy_db::notifications::prune(&w) {
            Ok(deleted) if deleted > 0 => {
                tracing::info!(deleted, "pruned stale notifications (retention 1 day)");
            }
            Ok(_) => {}
            Err(e) => {
                tracing::warn!(error = %e, "notification prune failed");
            }
        }
    } else {
        tracing::warn!(
            "prune_usage_and_dead_proxies: writer lock contention, skipping notification prune"
        );
    }
}

pub(crate) fn execute_vacuum_cycle(
    prune_pool: &Arc<openproxy_db::DbPool>,
    vac_status: &RwLock<crate::state::VacuumStatus>,
    interval_hours: u32,
    auto_vacuum: bool,
) {
    {
        let mut st = vac_status.write();
        st.in_progress = true;
    }
    let vacuum_result: rusqlite::Result<bool> = match prune_pool
        .try_writer_for(std::time::Duration::from_secs(30))
    {
        Some(w) => {
            let _ = w.pragma_update(None, "auto_vacuum", "INCREMENTAL");
            // Check how many free pages SQLite currently has
            let free_pages: i64 = w
                .query_row("PRAGMA freelist_count;", [], |r| r.get(0))
                .unwrap_or(0);

            if free_pages > 0 {
                // Perform incremental vacuum for up to free_pages (or chunks of 5000)
                let pages_to_vacuum = free_pages.min(5000);
                match w.pragma_update(None, "incremental_vacuum", pages_to_vacuum) {
                    Ok(()) => {
                        let _ = w.pragma_update(None, "wal_checkpoint", "TRUNCATE");
                        Ok(true)
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "incremental_vacuum failed, falling back to full VACUUM");
                        w.execute_batch("VACUUM;").map(|()| true)
                    }
                }
            } else {
                Ok(false)
            }
        }
        None => {
            tracing::warn!("execute_vacuum_cycle: writer lock contention, skipping cycle");
            Err(rusqlite::Error::SqliteFailure(
                rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
                Some("writer lock contention".into()),
            ))
        }
    };
    let now = chrono::Utc::now().to_rfc3339();
    let result_str = match vacuum_result {
        Ok(did_vacuum) => {
            if did_vacuum {
                let _ = prune_pool.reopen();
            }
            "ok".to_string()
        }
        Err(e) => e.to_string(),
    };
    {
        let mut st = vac_status.write();
        st.in_progress = false;
        st.last_run = Some(now);
        st.last_result = Some(result_str);
        if auto_vacuum {
            let next = chrono::Utc::now() + chrono::Duration::hours(i64::from(interval_hours));
            st.next_scheduled = Some(next.to_rfc3339());
        } else {
            st.next_scheduled = None;
        }
    }
}
