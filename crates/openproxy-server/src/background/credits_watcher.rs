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

mod chunk_io;
mod corroboration;
mod logs;
mod maintenance;
mod reorg_audit;
mod rpc;
mod rpc_pool;

use self::chunk_io::ReadChunk;
use self::corroboration::CorroborationError;
pub use self::logs::UsdcTransfer;
pub use self::maintenance::{CreditsExpiryService, CreditsSweepService};
use self::reorg_audit::ReorgAuditState;
pub use self::rpc::BaseRpc;
use openproxy_core::credits::orders::CONFIRMATION_GRACE_SECS;
use openproxy_db::DbPool;
use openproxy_types::config::CreditsConfig;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Maximum blocks per `eth_getLogs` call. Public Base providers commonly cap
/// ranges/results; 500 stays far inside those limits.
pub const MAX_BLOCK_CHUNK: i64 = 500;

/// Cap per chunk when multi-source corroboration is enabled (block-by-block
/// hash-pinned scan: 10 blocks <= 20 RPC calls, fitting cleanly inside the
/// chunk budget without cascading timeouts).
const MAX_CORROBORATED_BLOCK_CHUNK: i64 = 10;

const RPC_CHUNK_BUDGET: std::time::Duration = std::time::Duration::from_secs(15);
const RPC_AUDIT_BUDGET: std::time::Duration = std::time::Duration::from_secs(10);

/// Chunks one tick may process back-to-back during catch-up.
const MAX_CHUNKS_PER_TICK: usize = 40;
const MAX_NORMAL_FINALITY_LAG: i64 = 1_000;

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
        last.saturating_add(1)
    };
    if head < from_block {
        return None;
    }
    let chunk = if chunk < 1 { 1 } else { chunk };
    let chunk_end = from_block.saturating_add(chunk - 1);
    Some((from_block, if head < chunk_end { head } else { chunk_end }))
}

/// Outcome summary of one scan tick.
#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ScanReport {
    pub from_block: i64,
    pub to_block: i64,
    pub logs_seen: usize,
    #[serde(default)]
    pub ignored_senders: usize,
    #[serde(default)]
    pub rpc_index: usize,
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
    async fn bootstrap_target(&self, pool: &Arc<DbPool>) -> Result<i64, String> {
        let window_secs = i64::from(self.config.payment_window_minutes) * 60;
        // `expired` is deliberately INCLUDED. The matcher settles a transfer
        // while its BLOCK timestamp is inside `[created_at, expires_at +
        // grace]`, so a long-expired order can still be owed a payment made on
        // time. Requiring the window to be open *now* (the previous filter) is
        // exactly what dropped those deposits on a restart without a cursor.
        let oldest_unsettled = pool
            .spawn_read(move |r| {
                r.query_row(
                    "SELECT CAST(strftime('%s', MIN(created_at)) AS INTEGER)                      FROM credit_orders WHERE status IN ('pending','expired')",
                    [],
                    |row| row.get::<_, Option<i64>>(0),
                )
                .map_err(openproxy_db::error::map_db_error)
            })
            .await
            .map_err(|e| format!("read oldest unsettled order: {e}"))?;
        let now = chrono::Utc::now().timestamp();
        Ok(bootstrap_target_ts(now, window_secs, oldest_unsettled))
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
        let mut rpc_pool = rpc_pool::RpcPool::new(&self.config);
        self.tick_cancellable_with_audit_state(cancel, &audit_state, &mut rpc_pool)
            .await
    }

    async fn tick_cancellable_with_audit_state(
        &self,
        cancel: &openproxy_adapters::upstream::CancellationToken,
        audit_state: &ReorgAuditState,
        rpc_pool: &mut rpc_pool::RpcPool,
    ) -> Result<ScanReport, String> {
        let pool = Arc::clone(&self.db_pool);
        let mut report = ScanReport::default();

        let (mut last, mut last_hash) = pool
            .spawn_read(openproxy_db::credits_ledger::watcher_checkpoint)
            .await
            .map_err(|e| format!("read watcher cursor: {e}"))?;
        let corroborated = !self.config.rpc_fallbacks.is_empty();
        if corroborated && last > 0 && last_hash.is_none() {
            return Err(format!(
                "checkout RPC failover paused: legacy cursor {last} has no verified hash; reconcile before enabling fallbacks"
            ));
        }
        let mut processed = 0usize;
        let mut idle_source = None;
        let mut last_committed_source: Option<(usize, String)> = None;
        let mut max_observed_head = last;
        let mut pending_read_failed = false;
        let mut any_endpoint_failed = false;
        let mut healthy_behind_cursor = false;
        let mut waiting_for_peers = false;
        let mut waiting_source: Option<(usize, BaseRpc, &str, i64)> = None;
        let mut checkpoint_conflict = None;
        let mut last_error = "all checkout RPC endpoints are cooling down".to_string();
        'endpoints: for index in rpc_pool.ready_indices() {
            if cancel.is_cancelled() {
                return Err("credits watcher cancelled".into());
            }
            let Some((url, mut chunk)) = rpc_pool.ready(index) else {
                continue;
            };
            if corroborated {
                chunk = chunk.min(MAX_CORROBORATED_BLOCK_CHUNK);
            }
            let rpc = BaseRpc::new(url.clone(), Arc::clone(&self.upstream_client))
                .with_cancel(cancel.child());
            let selected = async {
                let chain = rpc.chain_id().await?;
                if chain != self.config.chain_id {
                    return Err(format!(
                        "rpc chain id {chain} != configured chain_id {}",
                        self.config.chain_id
                    ));
                }
                let (head, tag, finalized_hash) = if corroborated {
                    let (head, hash) = rpc.finalized_identity().await?;
                    (head, "finalized", Some(hash))
                } else {
                    let (head, tag) = rpc.finality_head().await?;
                    (head, tag, None)
                };
                // A provider that advertises work but cannot validate its
                // headers must not be masked by an idle backup.
                let validation = async {
                    if let Some(hash) = &finalized_hash
                        && &rpc.block_identity(head).await?.0 != hash
                    {
                        return Err("RPC numbered block disagrees with finalized head".into());
                    }
                    if head >= last
                        && let Some(expected) = &last_hash
                    {
                        let (observed, _) = rpc.block_identity(last).await?;
                        if &observed != expected {
                            let conflict = format!(
                                "RPC #{index} disagrees with persisted checkpoint at block {last}: expected {expected}, observed {observed}"
                            );
                            checkpoint_conflict = Some(conflict.clone());
                            tracing::error!(
                                %conflict,
                                "checkout watcher detected a checkpoint conflict"
                            );
                            return Err(conflict);
                        }
                    }
                    Ok::<_, String>(())
                }
                .await;
                if let Err(error) = validation {
                    pending_read_failed |= head > last;
                    return Err(error);
                }

                Ok::<_, String>((head, tag, finalized_hash))
            }
            .await;
            let (head, head_tag, finalized_hash) = match selected {
                Ok((head, tag, hash)) if head > last => (head, tag, hash),
                Ok((head, tag, _)) if head == last => {
                    // A healthy idle endpoint is not evidence that other
                    // endpoints have no newer safe blocks.
                    if idle_source.is_none() && processed == 0 {
                        idle_source = Some((index, rpc, tag));
                    }
                    continue;
                }
                Ok((head, _, _)) => {
                    if last.saturating_sub(head) <= MAX_NORMAL_FINALITY_LAG {
                        healthy_behind_cursor = true;
                        tracing::debug!(
                            rpc_index = index,
                            head,
                            cursor = last,
                            "checkout RPC finalized head is behind persisted cursor"
                        );
                    } else {
                        any_endpoint_failed = true;
                        let msg = format!(
                            "checkout RPC #{index} finalized head {head} lags persisted cursor {last} by more than {MAX_NORMAL_FINALITY_LAG} blocks"
                        );
                        tracing::warn!(rpc_index = index, head, cursor = last, "{msg}");
                        last_error = msg;
                    }
                    continue;
                }
                Err(e) => {
                    any_endpoint_failed = true;
                    rpc_pool.failed_with_reason(index, &e);
                    last_error = e;
                    continue;
                }
            };
            max_observed_head = max_observed_head.max(head);
            report.head_tag = head_tag.to_string();
            report.rpc_index = index;
            let boot_from = if last == 0 {
                let target = self.bootstrap_target(&pool).await?;
                match rpc.first_block_at_or_after(head, target).await {
                    Ok(start) => start.min(head),
                    Err(e) => {
                        any_endpoint_failed = true;
                        rpc_pool.failed_with_reason(index, &e);
                        last_error = e;
                        continue;
                    }
                }
            } else {
                0
            };
            let mut effective_head = head;
            let mut peer_clamped_once = false;
            while processed < MAX_CHUNKS_PER_TICK {
                if cancel.is_cancelled() {
                    return Err("credits watcher cancelled".into());
                }
                let Some((from, to)) = scan_window(last, effective_head, boot_from, chunk) else {
                    break;
                };
                let read = match tokio::time::timeout(
                    RPC_CHUNK_BUDGET,
                    self.read_chunk(&rpc, from, to, last_hash.as_deref()),
                )
                .await
                {
                    Err(_) => {
                        pending_read_failed = true;
                        rpc_pool.limit_chunk(index, (to - from + 1) / 2);
                        rpc_pool.failed_with_reason(index, "checkout RPC chunk deadline exceeded");
                        last_error = "checkout RPC chunk deadline exceeded".into();
                        continue 'endpoints;
                    }
                    Ok(Ok(read))
                        if to == head
                            && finalized_hash
                                .as_ref()
                                .is_some_and(|hash| hash != &read.end_hash) =>
                    {
                        pending_read_failed = true;
                        rpc_pool.failed_with_reason(
                            index,
                            "RPC scan disagrees with finalized head hash",
                        );
                        last_error = "RPC scan disagrees with finalized head hash".into();
                        continue 'endpoints;
                    }
                    Ok(Ok(read)) => read,
                    Ok(Err(e)) if to > from && rpc_pool::is_log_range_limit(&e) => {
                        // Shrink only explicit log-size/range failures, never
                        // a rate limit. The lower bound and cursor stay put.
                        chunk = (to - from + 1) / 2;
                        rpc_pool.limit_chunk(index, chunk);
                        continue;
                    }
                    Ok(Err(e)) => {
                        pending_read_failed = true;
                        rpc_pool.failed_with_reason(index, &e);
                        last_error = e;
                        continue 'endpoints;
                    }
                };
                if finalized_hash.is_some() {
                    match self
                        .verify_chunk_with_peer(
                            rpc_pool,
                            index,
                            (from, to),
                            last_hash.as_deref(),
                            &read,
                            cancel,
                        )
                        .await
                    {
                        Ok(()) => {}
                        Err(CorroborationError::Cancelled) => {
                            return Err("credits watcher cancelled".into());
                        }
                        Err(CorroborationError::ChunkTooLarge { max_peer_chunk }) => {
                            let clamped = max_peer_chunk.max(1);
                            if clamped < chunk {
                                tracing::debug!(
                                    rpc_index = index,
                                    from,
                                    to,
                                    chunk,
                                    max_peer_chunk = clamped,
                                    "shrinking chunk to match corroborating peer chunk cap"
                                );
                                chunk = clamped;
                                rpc_pool.limit_chunk(index, clamped);
                                continue;
                            }
                            pending_read_failed = true;
                            last_error =
                                "checkout RPC corroborating peers cannot cover range".into();
                            continue 'endpoints;
                        }
                        Err(CorroborationError::WaitingForPeers { max_peer_head }) => {
                            if max_peer_head >= from && max_peer_head < to && !peer_clamped_once {
                                tracing::debug!(
                                    rpc_index = index,
                                    from,
                                    to,
                                    max_peer_head,
                                    "clamping chunk to corroborating peer finalized head"
                                );
                                effective_head = max_peer_head;
                                peer_clamped_once = true;
                                continue;
                            }
                            waiting_for_peers = true;
                            tracing::debug!(
                                rpc_index = index,
                                from,
                                to,
                                max_peer_head,
                                "waiting for corroborating peers to reach finalized block"
                            );
                            if processed == 0 && waiting_source.is_none() {
                                waiting_source = Some((index, rpc, head_tag, head));
                            }
                            continue 'endpoints;
                        }
                        Err(
                            CorroborationError::Disagreement(error)
                            | CorroborationError::Unavailable(error),
                        ) => {
                            pending_read_failed = true;
                            last_error = error;
                            continue 'endpoints;
                        }
                    }
                }
                // Database errors never switch HTTP endpoints.
                let next_hash = read.end_hash.clone();
                self.apply_chunk(&pool, read, (last, last_hash.clone()), to, &mut report)
                    .await?;
                last_hash = Some(next_hash);
                if processed == 0 {
                    report.from_block = from;
                }
                processed += 1;
                last = to;
                report.to_block = to;
                report.rpc_index = index;
                last_committed_source = Some((index, url.clone()));
                if to >= effective_head {
                    break;
                }
            }
            if processed == 0 {
                report.from_block = last;
                report.to_block = if waiting_for_peers {
                    last
                } else {
                    effective_head
                };
            }
            self.run_reorg_audit_step(
                (index, &rpc),
                head,
                audit_state,
                rpc_pool,
                &mut report,
                true,
            )
            .await;
            report.backlog_blocks = head.saturating_sub(report.to_block).max(0);
            return Ok(report);
        }
        // Preserve already-committed progress if a later chunk failed in this tick.
        if processed > 0 {
            if waiting_for_peers {
                tracing::debug!(
                    from_block = report.from_block,
                    to_block = report.to_block,
                    chunks_committed = processed,
                    "credits watcher tick stopped after partial progress while waiting for peers"
                );
            } else {
                tracing::warn!(
                    error = %last_error,
                    from_block = report.from_block,
                    to_block = report.to_block,
                    chunks_committed = processed,
                    "credits watcher tick stopped after partial progress; returning committed report"
                );
            }
            if let Some((index, url)) = last_committed_source {
                report.rpc_index = index;
                let rpc = BaseRpc::new(url, Arc::clone(&self.upstream_client))
                    .with_cancel(cancel.child());
                self.run_reorg_audit_step(
                    (index, &rpc),
                    report.to_block,
                    audit_state,
                    rpc_pool,
                    &mut report,
                    false,
                )
                .await;
            }
            report.backlog_blocks = max_observed_head.saturating_sub(report.to_block).max(0);
            return Ok(report);
        }
        // An idle source can keep the audit running, but cannot confirm
        // progress if another node reported pending blocks that we could not read.
        if let Some((index, rpc, tag)) = idle_source {
            report.from_block = last;
            report.to_block = last;
            report.rpc_index = index;
            report.head_tag = tag.to_string();
            self.run_reorg_audit_step(
                (index, &rpc),
                last,
                audit_state,
                rpc_pool,
                &mut report,
                true,
            )
            .await;
            if !pending_read_failed && checkpoint_conflict.is_none() {
                return Ok(report);
            }
        }
        if let Some((index, rpc, tag, head)) = waiting_source
            && !pending_read_failed
            && checkpoint_conflict.is_none()
        {
            report.from_block = last;
            report.to_block = last;
            report.rpc_index = index;
            report.head_tag = tag.to_string();
            self.run_reorg_audit_step(
                (index, &rpc),
                head,
                audit_state,
                rpc_pool,
                &mut report,
                true,
            )
            .await;
            report.backlog_blocks = max_observed_head.saturating_sub(last).max(0);
            return Ok(report);
        }
        if healthy_behind_cursor
            && !any_endpoint_failed
            && !pending_read_failed
            && checkpoint_conflict.is_none()
        {
            report.from_block = last;
            report.to_block = last;
            report.backlog_blocks = 0;
            return Ok(report);
        }
        Err(checkpoint_conflict.unwrap_or(last_error))
    }

    async fn run_reorg_audit_step(
        &self,
        (index, rpc): (usize, &BaseRpc),
        safe_head: i64,
        audit_state: &ReorgAuditState,
        rpc_pool: &mut rpc_pool::RpcPool,
        report: &mut ScanReport,
        mark_success: bool,
    ) {
        match tokio::time::timeout(
            RPC_AUDIT_BUDGET,
            self.audit_reorged_credits(&self.db_pool, rpc, safe_head, audit_state),
        )
        .await
        {
            Ok(Ok(alerts)) => {
                if mark_success {
                    rpc_pool.succeeded(index);
                }
                report.reorg_alerts += alerts;
            }
            Ok(Err(e)) => {
                rpc_pool.failed_with_reason(index, &e);
                tracing::warn!(error = %e, "credits watcher reorg audit incomplete");
            }
            Err(_) => {
                rpc_pool.failed_with_reason(index, "credits watcher reorg audit deadline exceeded");
                tracing::warn!("credits watcher reorg audit deadline exceeded");
            }
        }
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
        let mut rpc_pool = rpc_pool::RpcPool::new(&self.config);
        let mut last_warn: Option<(String, std::time::Instant)> = None;
        const WARN_THROTTLE: std::time::Duration = std::time::Duration::from_secs(120);
        loop {
            tokio::select! {
                () = cancel.cancelled() => {
                    tracing::info!("credits watcher stopping");
                    return;
                }
                _ = ticker.tick() => {
                    match self
                        .tick_cancellable_with_audit_state(&cancel, &audit_state, &mut rpc_pool)
                        .await
                    {
                        Ok(report) if report.logs_seen > 0 || report.credited > 0 => {
                            last_warn = None;
                            tracing::info!(
                                from = report.from_block,
                                to = report.to_block,
                                logs = report.logs_seen,
                                credited = report.credited,
                                already_seen = report.already_seen,
                                unmatched = report.unmatched,
                                ignored_senders = report.ignored_senders,
                                order_expired = report.order_expired,
                                backlog_blocks = report.backlog_blocks,
                                head_tag = %report.head_tag,
                                rpc_index = report.rpc_index,
                                reorg_alerts = report.reorg_alerts,
                                "credits watcher tick"
                            );
                        }
                        Ok(_) => {
                            last_warn = None;
                        }
                        Err(e) => {
                            let now = std::time::Instant::now();
                            let should_warn = last_warn.as_ref().is_none_or(|(prev, at)| {
                                prev != &e || now.duration_since(*at) >= WARN_THROTTLE
                            });
                            if should_warn {
                                tracing::warn!(
                                    error = %e,
                                    "credits watcher tick failed; will resume from the last committed block"
                                );
                                last_warn = Some((e, now));
                            } else {
                                tracing::debug!(
                                    error = %e,
                                    "credits watcher tick failed (throttled); will resume from the last committed block"
                                );
                            }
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
