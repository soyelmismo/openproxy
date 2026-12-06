//! Post-scan reorg audit for credits sitting in the `(finalized, safe]` zone.

use super::{BaseRpc, CreditsWatcherService};
use openproxy_db::DbPool;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

pub(super) struct ReorgAuditState {
    last_audited_finalized: AtomicI64,
    last_audited_safe_head: AtomicI64,
}

impl ReorgAuditState {
    pub(super) const fn new() -> Self {
        Self {
            last_audited_finalized: AtomicI64::new(-1),
            last_audited_safe_head: AtomicI64::new(-1),
        }
    }
}

impl CreditsWatcherService {
    /// Re-verify credits that sit in the reorgable zone `(finalized, safe]`.
    /// A payment credited from a `safe` block that a later reorg drops is a
    /// CRITICAL: the ledger credit stands while the chain no longer carries
    /// the transfer. Capped at 64 receipts per tick; as `finalized` advances,
    /// verified payments leave the zone naturally.
    pub(super) async fn audit_reorged_credits(
        &self,
        pool: &Arc<DbPool>,
        rpc: &BaseRpc,
        safe_head: i64,
        audit_state: &ReorgAuditState,
    ) -> Result<usize, String> {
        let finalized = match rpc.block_number("finalized").await {
            Ok(Some(n)) => n,
            // No finalized tag to audit against: nothing we can verify.
            Ok(None) => return Ok(0),
            // The audit must not fail the tick on a flaky method.
            Err(e) => return Err(format!("finalized head unavailable: {e}")),
        };
        let last_finalized = audit_state.last_audited_finalized.load(Ordering::Relaxed);
        let last_safe = audit_state.last_audited_safe_head.load(Ordering::Relaxed);
        if finalized >= safe_head || (finalized <= last_finalized && safe_head <= last_safe) {
            return Ok(0);
        }
        let rows = pool
            .spawn_read(move |r| {
                let mut stmt = r
                    .prepare(
                        "SELECT mp.tx_hash FROM matched_payments mp                          JOIN credit_orders o ON o.id = mp.order_id                          WHERE mp.outcome = 'credited'                            AND mp.block_number > ?1 AND mp.block_number <= ?2                          ORDER BY mp.block_number DESC LIMIT 64",
                    )
                    .map_err(openproxy_db::error::map_db_error)?;
                let rows = stmt
                    .query_map(rusqlite::params![finalized, safe_head], |row| {
                        row.get::<_, String>(0)
                    })
                    .map_err(openproxy_db::error::map_db_error)?
                    .collect::<std::result::Result<Vec<_>, _>>()
                    .map_err(openproxy_db::error::map_db_error)?;
                Ok(rows)
            })
            .await
            .map_err(|e| format!("read at-risk credits: {e}"))?;
        let mut alerts = 0usize;
        for tx_hash in rows {
            match rpc.transaction_receipt(&tx_hash).await {
                Ok(Some(true)) => {}
                Err(e) => return Err(e),
                other => {
                    alerts += 1;
                    tracing::error!(
                        tx_hash = %tx_hash,
                        receipt = ?other,
                        "CRITICAL: reorg dropped or reverted an on-chain transfer that already                          credited an order — manual review required"
                    );
                }
            }
        }
        audit_state
            .last_audited_finalized
            .store(finalized, Ordering::Relaxed);
        audit_state
            .last_audited_safe_head
            .store(safe_head, Ordering::Relaxed);
        Ok(alerts)
    }
}
