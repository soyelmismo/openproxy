//! On-chain USDC top-up watcher (Base L2).
//!
//! One background task polls a Base JSON-RPC node for USDC `Transfer` logs
//! whose `to` is the single collector address, and feeds each log to
//! `openproxy_core::credits::matcher::apply_payment_at`, which owns the
//! idempotency (`matched_payments` PK) and the compare-and-swap that makes a
//! payment credit exactly one order exactly once.
//!
//! The scanner only discovers logs and advances the persisted cursor; all
//! assignment logic lives in the core module, so the money path is testable
//! without a network. Hardening rules (money path):
//!
//! - **Bounded chunks, catch-up per tick.** Each `eth_getLogs` call covers at
//!   most [`MAX_BLOCK_CHUNK`] blocks and the cursor advances after that chunk
//!   succeeds. A tick then keeps scanning further chunks (up to
//!   [`MAX_CHUNKS_PER_TICK`]) until the finality head is covered, so a long
//!   downtime catches up in a few intervals instead of one chunk per interval,
//!   while no single request ever asks a provider for a range it rejects.
//! - **Chain identity.** `eth_chainId` must equal `credits.chain_id` before
//!   any log is trusted; the wrong RPC would otherwise mean silent zero logs.
//! - **Finality, fail closed.** `safe` is preferred, then `finalized`. If the
//!   node offers neither, the tick fails and the cursor is held: the watcher
//!   never credits a `latest` head by subtracting a heuristic reorg margin.
//! - **Bootstrap anchored on the oldest unsettled order.** With no cursor yet,
//!   the watcher does not start "from now" nor from a fixed lookback: it starts
//!   at the block that carries the `created_at` of the oldest still unsettled
//!   order (`pending` or `expired`), located by a BOUNDED binary search over
//!   block timestamps (`eth_getBlockByNumber`, at most
//!   [`MAX_BLOCK_TIME_SEARCH_STEPS`] probes). Rationale is the matcher's own
//!   rule: a transfer counts when its BLOCK timestamp falls inside
//!   `[created_at, expires_at + grace]`. A payment made inside that window and
//!   only processed days later — process down, cursor lost, order already
//!   expired — is therefore still credited; filtering the bootstrap on "still
//!   payable NOW" dropped exactly those payments. With no unsettled order the
//!   configured payment window bounds the replay. There is deliberately NO age
//!   cap: a tick already scans at most [`MAX_CHUNKS_PER_TICK`] ×
//!   [`MAX_BLOCK_CHUNK`] blocks and the timestamp search costs at most
//!   [`MAX_BLOCK_TIME_SEARCH_STEPS`] probes, so an order unsettled for months
//!   is caught up incrementally across ticks instead of having its payment
//!   dropped by an arbitrary horizon (`start.max(head - 90 days)` silently
//!   discarded valid, already-paid deposits). A finality head that lags the
//!   wall clock starts the scan AT the head (no block at or below it can carry
//!   a payment for the order yet) and then catches up incrementally, never
//!   above the finality head.
//! - **Strict decoding.** `removed` logs are skipped, contract/topic/data/tx
//!   sizes are validated, and a malformed log aborts the tick WITHOUT
//!   advancing the cursor. Zero-value and > `i64` transfers are VALID ERC-20
//!   transfers: they are ignored terminally (never credited, never truncated,
//!   never cursor-blocking) so a dust attack cannot wedge the checkout.
//! - **Block time, not wall clock.** Every credited payment is matched against
//!   the block timestamp (`eth_getBlockByNumber`), so a delayed confirmation
//!   cannot turn an on-time payment into a late one.
//!
//! ## Configuration is frozen for the process lifetime
//!
//! `rpc_url`, `usdc_address`, `collector_address`, `chain_id` and the payment
//! window are copied at startup. There is no hot reload: the admin switch
//! (`gateway_enabled`) is DB-backed and instant, but changing the collector or
//! the RPC requires a restart. A restart with a new collector makes orders
//! quoted with the old collector **unmatchable** by this watcher, so drain
//! pending orders first (or reconcile them manually). Do not promise hot
//! destination changes.

mod logs;
mod maintenance;
mod rpc;

pub use self::logs::UsdcTransfer;
pub use self::maintenance::{CreditsExpiryService, CreditsSweepService};
pub use self::rpc::BaseRpc;
use openproxy_core::credits::matcher::{PaymentBlock, PaymentOutcome};
use openproxy_core::credits::orders::CONFIRMATION_GRACE_SECS;
use openproxy_db::DbPool;
use openproxy_types::config::CreditsConfig;
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;

/// Maximum blocks per `eth_getLogs` call. Public Base providers commonly cap
/// ranges/results; 500 stays far inside those limits.
pub const MAX_BLOCK_CHUNK: i64 = 500;

/// Chunks one tick may process back-to-back. A long outage (hours of blocks)
/// is caught up within a few intervals instead of one chunk per interval, and
/// the cap keeps a single tick from monopolising the writer for minutes.
pub const MAX_CHUNKS_PER_TICK: usize = 40;

/// Slack ahead of an order's `created_at` when locating its block: the DB
/// stores wall-clock seconds (`datetime('now')`) and the matcher compares them
/// with block timestamps, so a couple of minutes of skew must not cut the
/// payment out of range.
const BOOTSTRAP_TIME_MARGIN_SECS: i64 = 120;
/// `eth_getBlockByNumber` probes allowed to locate the block at a timestamp.
/// The search interval is `[0, head]`, so `log2(i64::MAX)` (63) steps always
/// converge; 64 bounds a node whose timestamps do not behave monotonically.
const MAX_BLOCK_TIME_SEARCH_STEPS: usize = 64;

/// Wall-clock timestamp a fresh cursor must start from.
///
/// The matcher accepts a transfer while its BLOCK timestamp is inside
/// `[created_at, expires_at + grace]`, so the earliest block that can settle an
/// unsettled order is the one carrying its `created_at` — not "now", and not
/// "now minus the configured window". Anchoring on `now` (or on orders that are
/// still payable at startup) is what lost payments made inside an order's
/// window and only processed after a crash: the order was `expired` by then,
/// yet the payment was valid.
///
/// With no unsettled order there is nothing old to find, so the configured
/// payment window plus the confirmation grace bounds the replay. Both paths are
/// clamped at genesis and never negative.
const fn bootstrap_target_ts(
    now: i64,
    window_secs: i64,
    oldest_unsettled_created_at: Option<i64>,
) -> i64 {
    let target = match oldest_unsettled_created_at {
        Some(created) => created.saturating_sub(BOOTSTRAP_TIME_MARGIN_SECS),
        None => {
            let window = if window_secs > 0 { window_secs } else { 0 };
            now.saturating_sub(window.saturating_add(CONFIRMATION_GRACE_SECS))
                .saturating_sub(BOOTSTRAP_TIME_MARGIN_SECS)
        }
    };
    if target < 0 { 0 } else { target }
}

///
/// With no cursor (first boot) the window starts at `boot_from`, the block that
/// carries the oldest unsettled order's `created_at` (see
/// [`bootstrap_target_ts`]). A head older than that timestamp starts the scan AT
/// the head — no block at or below it can carry a payment for that order yet —
/// which also pins the cursor so the following ticks are incremental instead of
/// repeating the timestamp search. From then on the window is strictly
/// incremental and capped at [`MAX_BLOCK_CHUNK`].
const fn scan_window(last: i64, head: i64, boot_from: i64, chunk: i64) -> Option<(i64, i64)> {
    let from_block = if last == 0 {
        let first = if boot_from > 0 { boot_from } else { 0 };
        if head < first { head } else { first }
    } else {
        if head <= last {
            return None;
        }
        last + 1
    };
    if head < from_block {
        return None;
    }
    let chunk = if chunk < 1 { 1 } else { chunk };
    let chunk_end = from_block + chunk - 1;
    Some((from_block, if head < chunk_end { head } else { chunk_end }))
}

/// Outcome summary of one scan tick.
#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ScanReport {
    pub from_block: i64,
    pub to_block: i64,
    pub logs_seen: usize,
    pub credited: usize,
    pub already_seen: usize,
    pub unmatched: usize,
    /// Matched an order whose window had run out (deposit needs a human).
    pub order_expired: usize,
    /// Blocks still pending behind this bounded chunk.
    pub backlog_blocks: i64,
    /// Finality tag of the head this tick scanned (`safe` or `finalized`).
    pub head_tag: String,
    /// Reorg alarms this tick: transfers that had already credited an order
    /// but are no longer carried by the chain (removed flag or missing
    /// receipt). Each one is CRITICAL-logged; the operator must review the
    /// credit. Root fix for the silent reorg persistence (audit A2-06).
    pub reorg_alerts: usize,
}

/// Background service: poll Base for USDC transfers into the collector and
/// apply each one to the credit ledger.
struct ReorgAuditState {
    last_audited_finalized: std::sync::atomic::AtomicI64,
    last_audited_safe_head: std::sync::atomic::AtomicI64,
}

impl ReorgAuditState {
    const fn new() -> Self {
        Self {
            last_audited_finalized: std::sync::atomic::AtomicI64::new(-1),
            last_audited_safe_head: std::sync::atomic::AtomicI64::new(-1),
        }
    }
}

pub struct CreditsWatcherService {
    pub db_pool: Arc<DbPool>,
    pub config: CreditsConfig,
    pub master_key: Arc<openproxy_db::MasterKey>,
    pub upstream_client: Arc<openproxy_adapters::upstream::UpstreamClient>,
}

impl CreditsWatcherService {
    /// First block a fresh cursor must replay: the block that carries the
    /// `created_at` of the oldest UNSETTLED order, or — with no such order — the
    /// configured payment window. Located with a bounded timestamp binary search
    /// (`O(log head)` probes) instead of a fixed block lookback, so a payment
    /// made inside an order's window and only processed days later (process
    /// down, cursor lost, order expired by then) is still inside the scan.
    ///
    /// There is NO additional age clamp on the origin. A fixed horizon
    /// (`start.max(head - 90 days)`) silently discarded exactly the deposits
    /// this function exists to recover: an order `expired` for a quarter still
    /// owes the transfer made inside its window. Bounding the work is already
    /// the tick's job — at most [`MAX_CHUNKS_PER_TICK`] × [`MAX_BLOCK_CHUNK`]
    /// blocks per tick, cursor advanced chunk by chunk — so an old origin only
    /// means a longer incremental catch-up, never an unbounded request and
    /// never a lost payment.
    async fn bootstrap_from_block(
        &self,
        pool: &Arc<DbPool>,
        rpc: &BaseRpc,
        head: i64,
    ) -> Result<i64, String> {
        let window_secs = i64::from(self.config.payment_window_minutes) * 60;
        // `expired` is deliberately INCLUDED. The matcher settles a transfer
        // while its BLOCK timestamp is inside `[created_at, expires_at +
        // grace]`, so a long-expired order can still be owed a payment made on
        // time. Requiring the window to be open *now* (the previous filter) is
        // exactly what dropped those deposits on a restart without a cursor.
        let oldest_unsettled = pool
            .spawn_read(move |r| {
                r.query_row(
                    "SELECT CAST(strftime('%s', MIN(created_at)) AS INTEGER) \
                     FROM credit_orders WHERE status IN ('pending','expired')",
                    [],
                    |row| row.get::<_, Option<i64>>(0),
                )
                .map_err(openproxy_db::error::map_db_error)
            })
            .await
            .map_err(|e| format!("read oldest unsettled order: {e}"))?;
        let now = chrono::Utc::now().timestamp();
        let target_ts = bootstrap_target_ts(now, window_secs, oldest_unsettled);
        let start = rpc.first_block_at_or_after(head, target_ts).await?;
        Ok(start.min(head))
    }

    /// One scan tick: verify the chain, read the cursor, then scan bounded
    /// chunks until the finality head is covered or [`MAX_CHUNKS_PER_TICK`]
    /// is reached. The cursor advances only after each chunk fully succeeds,
    /// so a failure retries the same range and a long outage catches up in
    /// consecutive increments.
    ///
    /// # Errors
    /// Transport/RPC failures, malformed logs, chain mismatch and DB
    /// failures.
    pub async fn tick(&self) -> Result<ScanReport, String> {
        let cancel = openproxy_adapters::upstream::CancellationToken::new();
        self.tick_cancellable(&cancel).await
    }

    pub async fn tick_cancellable(
        &self,
        cancel: &openproxy_adapters::upstream::CancellationToken,
    ) -> Result<ScanReport, String> {
        let audit_state = ReorgAuditState::new();
        self.tick_cancellable_with_audit_state(cancel, &audit_state)
            .await
    }

    async fn tick_cancellable_with_audit_state(
        &self,
        cancel: &openproxy_adapters::upstream::CancellationToken,
        audit_state: &ReorgAuditState,
    ) -> Result<ScanReport, String> {
        let pool = Arc::clone(&self.db_pool);
        let mut report = ScanReport::default();

        let mut last = pool
            .spawn_read(openproxy_db::credits_ledger::last_scanned_block)
            .await
            .map_err(|e| format!("read watcher cursor: {e}"))?;
        let rpc = BaseRpc::new(
            self.config.rpc_url.clone(),
            Arc::clone(&self.upstream_client),
        )
        .with_cancel(cancel.child());
        // Wrong network = zero logs forever. Refuse to scan.
        let chain = rpc.chain_id().await?;
        if chain != self.config.chain_id {
            return Err(format!(
                "rpc chain id {chain} != configured chain_id {}",
                self.config.chain_id
            ));
        }
        let (head, head_tag) = rpc.finality_head().await?;
        report.head_tag = head_tag.to_string();
        let boot_from = if last == 0 {
            self.bootstrap_from_block(&pool, &rpc, head).await?
        } else {
            0
        };
        let mut scanned_any = false;
        for _ in 0..MAX_CHUNKS_PER_TICK {
            if cancel.is_cancelled() {
                return Err("credits watcher cancelled".to_string());
            }
            let chunk = i64::from(self.config.max_block_chunk.max(1));
            let Some((from_block, to_block)) = scan_window(last, head, boot_from, chunk) else {
                break;
            };
            if !scanned_any {
                report.from_block = from_block;
                scanned_any = true;
            }
            self.scan_chunk(&pool, &rpc, from_block, to_block, &mut report)
                .await?;
            report.to_block = to_block;
            last = to_block;
            if to_block >= head {
                break;
            }
        }
        if !scanned_any {
            // Cursor already covers the head (or the node is behind it).
            report.from_block = last;
            report.to_block = head;
        }
        // Reorg audit (root fix, audit A2-06): the scanner polls with
        // eth_getLogs and never re-reads a block it already scanned, so a
        // reorg that DROPS an already-credited transfer would otherwise be
        // invisible forever. Re-verify the receipts of every payment credited
        // from a block in the reorgable (finalized, safe] zone and CRITICAL
        // the ones the chain no longer carries. Non-fatal by design: an RPC
        // hiccup must not hold the scan cursor.
        match self
            .audit_reorged_credits(&pool, &rpc, head, audit_state)
            .await
        {
            Ok(alerts) => report.reorg_alerts += alerts,
            Err(e) => {
                tracing::warn!(error = %e, "credits watcher reorg audit failed (non-fatal)")
            }
        }
        report.backlog_blocks = (head - report.to_block).max(0);
        Ok(report)
    }

    /// Re-verify credits that sit in the reorgable zone `(finalized, safe]`.
    /// A payment credited from a `safe` block that a later reorg drops is a
    /// CRITICAL: the ledger credit stands while the chain no longer carries
    /// the transfer. Capped at [`MAX_REORG_AUDIT_RECEIPTS`] receipts per tick;
    /// as `finalized` advances, verified payments leave the zone naturally.
    async fn audit_reorged_credits(
        &self,
        pool: &Arc<DbPool>,
        rpc: &BaseRpc,
        safe_head: i64,
        audit_state: &ReorgAuditState,
    ) -> Result<usize, String> {
        use std::sync::atomic::Ordering;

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
                        "SELECT mp.tx_hash FROM matched_payments mp \
                         JOIN credit_orders o ON o.id = mp.order_id \
                         WHERE mp.outcome = 'credited' \
                           AND mp.block_number > ?1 AND mp.block_number <= ?2 \
                         ORDER BY mp.block_number DESC LIMIT 64",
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
                other => {
                    alerts += 1;
                    tracing::error!(
                        tx_hash = %tx_hash,
                        receipt = ?other,
                        "CRITICAL: reorg dropped or reverted an on-chain transfer that already \
                         credited an order — manual review required"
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

    /// Fetch, decode and settle one inclusive block range, then advance the
    /// cursor. Counts accumulate into `report`.
    async fn scan_chunk(
        &self,
        pool: &Arc<DbPool>,
        rpc: &BaseRpc,
        from_block: i64,
        to_block: i64,
        report: &mut ScanReport,
    ) -> Result<(), String> {
        let (mut transfers, removed_logs) = rpc
            .transfer_logs(
                &self.config.usdc_address,
                &self.config.collector_address,
                from_block,
                to_block,
            )
            .await?;
        // Range-reachability probe (audit round 2, V-03/A4-09): `eth_getLogs`
        // behind a load balancer can be served by a node that lags behind the
        // one that answered `finality_head`, silently missing the range's
        // logs; the tick would then mark the chunk as scanned and its payments
        // are lost with no error, no unmatched row, nothing. One extra round
        // trip verifies the serving infrastructure can actually produce the
        // range's END BLOCK before the cursor advances; a node that cannot
        // fails the tick, the cursor is held and the next tick rescans the
        // same range. (Residual risk: when the probe and the getLogs land on
        // differently-lagged nodes behind the same LB the window narrows but
        // does not close — a dedicated RPC endpoint or sticky sessions close
        // it fully.)
        let probed = rpc
            .block_number(&format!("0x{to_block:x}"))
            .await
            .map_err(|e| format!("range probe for block {to_block}: {e}"))?;
        match probed {
            Some(n) if n == to_block => {}
            Some(n) => {
                return Err(format!(
                    "rpc returned block {n} for the end of the scanned range \
                     (expected {to_block}); cursor held, will rescan"
                ));
            }
            None => {
                return Err(format!(
                    "rpc does not know block {to_block} (the end of the scanned \
                     range); cursor held, will rescan"
                ));
            }
        }
        // Apply in chain order: a provider that returns logs out of order must
        // not let an OLD payment land after (and expire) a NEWER plan order.
        transfers.sort_by_key(|t| (t.block_number, t.log_index));
        report.logs_seen += transfers.len();

        // Reorg observability: a `removed: true` log whose transfer already
        // credited an order means the chain replaced that block. The credit
        // stands but the operator must know — silent persistence is the bug
        // (audit A2-06).
        for (tx_hash, log_index) in removed_logs {
            let lookup_tx = tx_hash.clone();
            let outcome: Option<String> = pool
                .spawn_read(move |r| {
                    r.query_row(
                        "SELECT outcome FROM matched_payments \
                         WHERE tx_hash = ?1 AND log_index = ?2",
                        rusqlite::params![lookup_tx, log_index],
                        |row| row.get(0),
                    )
                    .optional()
                    .map_err(openproxy_db::error::map_db_error)
                })
                .await
                .map_err(|e| format!("read removed log outcome: {e}"))?;
            if outcome.as_deref() == Some("credited") {
                report.reorg_alerts += 1;
                tracing::error!(
                    tx_hash = %tx_hash,
                    log_index,
                    "CRITICAL: reorg removed a log that already credited an order — \
                     manual review required"
                );
            }
        }

        // Block time (UTC) per block that carries transfers. Matching against
        // the chain clock, not the server wall clock, is what makes a delayed
        // `safe` confirmation fair to the buyer.
        let mut timestamps: HashMap<i64, i64> = HashMap::new();
        for t in &transfers {
            if let std::collections::hash_map::Entry::Vacant(entry) =
                timestamps.entry(t.block_number)
            {
                let ts = rpc.block_timestamp(t.block_number).await?;
                entry.insert(ts);
            }
        }
        // Bounded group commit preserves chain order and releases the writer
        // between batches. A failed batch rolls back in full and holds the
        // cursor, so retry cannot lose a transfer or publish a partial
        // outcome. 64 per batch: each batch carries 64 matcher passes, so
        // halving it doubles how often the writer is released for the
        // checkout/delivery traffic that shares it.
        for batch in transfers.chunks(64) {
            let items = batch
                .iter()
                .map(|t| {
                    Ok(openproxy_core::credits::matcher::PaymentInput {
                        tx_hash: t.tx_hash.clone(),
                        log_index: t.log_index,
                        block: PaymentBlock {
                            number: t.block_number,
                            timestamp: *timestamps
                                .get(&t.block_number)
                                .ok_or("missing block timestamp for transfer")?,
                        },
                        amount_units: t.amount_units,
                        from_address: Some(t.from_address.clone()),
                    })
                })
                .collect::<Result<Vec<_>, String>>()?;
            let master = Arc::clone(&self.master_key);
            let tolerance_units = self.config.payment_tolerance_units;
            let outcomes = pool
                .spawn_write(move |w| {
                    openproxy_core::credits::matcher::apply_payments_batch(
                        w,
                        &master,
                        &items,
                        tolerance_units,
                    )
                })
                .await
                .map_err(|e| format!("apply payment batch: {e}"))?;
            for outcome in outcomes {
                match outcome {
                    PaymentOutcome::Credited { .. } => report.credited += 1,
                    PaymentOutcome::AlreadySeen { .. } => report.already_seen += 1,
                    PaymentOutcome::OrderExpired { .. } => report.order_expired += 1,
                    PaymentOutcome::Unmatched { .. } => report.unmatched += 1,
                }
            }
        }

        // Advance the cursor only after this chunk was fully applied.
        pool.spawn_write(move |w| {
            openproxy_db::credits_ledger::set_last_scanned_block(w, to_block)
        })
        .await
        .map_err(|e| format!("advance watcher cursor: {e}"))?;
        Ok(())
    }
}

impl crate::background::BackgroundService for CreditsWatcherService {
    fn name(&self) -> &'static str {
        "credits_watcher"
    }

    async fn run(&self, cancel: openproxy_adapters::upstream::CancellationToken) {
        let interval = std::time::Duration::from_secs(self.config.scan_interval_secs.max(2));
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let audit_state = ReorgAuditState::new();
        loop {
            tokio::select! {
                () = cancel.cancelled() => {
                    tracing::info!("credits watcher stopping");
                    return;
                }
                _ = ticker.tick() => {
                    match self
                        .tick_cancellable_with_audit_state(&cancel, &audit_state)
                        .await
                    {
                        Ok(report) if report.logs_seen > 0 || report.credited > 0 => {
                            tracing::info!(
                                from = report.from_block,
                                to = report.to_block,
                                logs = report.logs_seen,
                                credited = report.credited,
                                already_seen = report.already_seen,
                                unmatched = report.unmatched,
                                order_expired = report.order_expired,
                                backlog_blocks = report.backlog_blocks,
                                head_tag = %report.head_tag,
                                reorg_alerts = report.reorg_alerts,
                                "credits watcher tick"
                            );
                        }
                        Ok(_) => {}
                        Err(e) => {
                            tracing::warn!(error = %e, "credits watcher tick failed; cursor held, will retry");
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "../../tests/unit/background__credits_watcher__tests.rs"]
mod tests;
