//! Read and apply bounded block chunks for the on-chain credits watcher.

use super::{BaseRpc, CreditsWatcherService, ScanReport, UsdcTransfer};
use openproxy_core::credits::matcher::{PaymentBlock, PaymentOutcome};
use openproxy_db::DbPool;
use rusqlite::OptionalExtension;
use std::collections::HashMap;
use std::sync::Arc;

pub(super) struct ReadChunk {
    pub(super) end_hash: String,
    pub(super) transfers: Vec<UsdcTransfer>,
    pub(super) removed_logs: Vec<(String, i64)>,
    pub(super) ignored: Vec<UsdcTransfer>,
    pub(super) timestamps: HashMap<i64, i64>,
}

impl CreditsWatcherService {
    /// Read and validate one inclusive block range without writing to SQLite.
    pub(super) async fn read_chunk(
        &self,
        rpc: &BaseRpc,
        from_block: i64,
        to_block: i64,
        previous_hash: Option<&str>,
    ) -> Result<ReadChunk, String> {
        let mut blocks = HashMap::new();
        let (mut transfers, removed_logs, end_block) = if !self.config.rpc_fallbacks.is_empty() {
            // A height-only getLogs cannot distinguish a truthful empty
            // result from a different backend answering for another fork.
            let mut wanted_parent = previous_hash.map(str::to_owned);
            let mut transfers = Vec::new();
            let mut removed_logs = Vec::new();
            for number in from_block..=to_block {
                let (hash, timestamp, parent) = rpc
                    .linked_block(number)
                    .await
                    .map_err(|e| format!("range probe for block {number}: {e}"))?;
                if wanted_parent
                    .as_ref()
                    .is_some_and(|expected| expected != &parent)
                {
                    return Err(format!("RPC changed branch at block {number}"));
                }
                let (logs, removed) = rpc
                    .transfer_logs(
                        &self.config.usdc_address,
                        &self.config.collector_address,
                        number,
                        number,
                        Some(&hash),
                    )
                    .await?;
                wanted_parent = Some(hash.clone());
                blocks.insert(number, (hash, timestamp));
                transfers.extend(logs);
                removed_logs.extend(removed);
            }
            let end = blocks
                .get(&to_block)
                .ok_or("missing terminal block")?
                .clone();
            if rpc.block_identity(to_block).await?.0 != end.0 {
                return Err(format!("RPC changed terminal block {to_block} during scan"));
            }
            (transfers, removed_logs, end)
        } else {
            let (transfers, removed_logs) = rpc
                .transfer_logs(
                    &self.config.usdc_address,
                    &self.config.collector_address,
                    from_block,
                    to_block,
                    None,
                )
                .await?;
            let end = rpc
                .block_identity(to_block)
                .await
                .map_err(|e| format!("range probe for block {to_block}: {e}"))?;
            blocks.insert(to_block, end.clone());
            (transfers, removed_logs, end)
        };
        // Apply in chain order: a provider that returns logs out of order must
        // not let an OLD payment land after (and expire) a NEWER plan order.
        transfers.sort_by_key(|t| (t.block_number, t.log_index));
        // Use the verified ERC-20 event sender, not the transaction signer.
        // Ignore before timestamp fetching and matching; keep cursor and reorg
        // handling unchanged. Exclusions are logged, not assigned to orders.
        let mut ignored = Vec::new();
        transfers.retain(|transfer| {
            if !self
                .config
                .ignored_transfer_senders
                .iter()
                .any(|sender| sender.eq_ignore_ascii_case(&transfer.from_address))
            {
                return true;
            }
            ignored.push(transfer.clone());
            false
        });

        // Block time (UTC) per block that carries transfers. Matching against
        // the chain clock, not the server wall clock, is what makes a delayed
        // `safe` confirmation fair to the buyer.
        let mut timestamps = HashMap::new();
        for t in transfers.iter().chain(&ignored) {
            if let std::collections::hash_map::Entry::Vacant(entry) = blocks.entry(t.block_number) {
                entry.insert(rpc.block_identity(t.block_number).await?);
            }
            let (hash, timestamp) = blocks
                .get(&t.block_number)
                .ok_or("missing block identity for transfer")?;
            if &t.block_hash != hash {
                return Err(format!("log block hash mismatch at {}", t.block_number));
            }
            timestamps.insert(t.block_number, *timestamp);
        }
        Ok(ReadChunk {
            end_hash: end_block.0,
            transfers,
            removed_logs,
            ignored,
            timestamps,
        })
    }

    pub(super) async fn apply_chunk(
        &self,
        pool: &Arc<DbPool>,
        read: ReadChunk,
        previous: (i64, Option<String>),
        to_block: i64,
        report: &mut ScanReport,
    ) -> Result<(), String> {
        let ReadChunk {
            end_hash,
            transfers,
            removed_logs,
            ignored,
            timestamps,
        } = read;
        report.logs_seen += transfers.len() + ignored.len();

        // Reorg observability: a `removed: true` log whose transfer already
        // credited an order means the chain replaced that block. The credit
        // stands but the operator must know — silent persistence is the bug
        // (audit A2-06).
        for (tx_hash, log_index) in removed_logs {
            let lookup_tx = tx_hash.clone();
            let outcome: Option<String> = pool
                .spawn_read(move |r| {
                    r.query_row(
                        "SELECT outcome FROM matched_payments                          WHERE tx_hash = ?1 AND log_index = ?2",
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
                    "CRITICAL: reorg removed a log that already credited an order —                      manual review required"
                );
            }
        }

        for transfer in ignored {
            report.ignored_senders += 1;
            tracing::info!(
                tx_hash = %transfer.tx_hash,
                log_index = transfer.log_index,
                from_address = %transfer.from_address,
                amount_units = transfer.amount_units,
                "credits watcher excluded USDC transfer by sender"
            );
        }
        // The range and checkpoint share one transaction, including the CAS.
        // No failed or stale range can leave balances behind.
        let items = transfers
            .into_iter()
            .map(|t| {
                Ok(openproxy_core::credits::matcher::PaymentInput {
                    tx_hash: t.tx_hash,
                    log_index: t.log_index,
                    block: PaymentBlock {
                        number: t.block_number,
                        timestamp: *timestamps
                            .get(&t.block_number)
                            .ok_or("missing block timestamp for transfer")?,
                    },
                    amount_units: t.amount_units,
                    from_address: Some(t.from_address),
                })
            })
            .collect::<Result<Vec<_>, String>>()?;
        let master = Arc::clone(&self.master_key);
        let tolerance = self.config.payment_tolerance_units;
        let outcomes = pool
            .spawn_write(move |w| {
                openproxy_core::credits::matcher::apply_payments_and_checkpoint(
                    w,
                    &master,
                    &items,
                    tolerance,
                    (previous.0, previous.1.as_deref()),
                    (to_block, &end_hash),
                )
            })
            .await
            .map_err(|e| format!("commit payment range and checkpoint: {e}"))?;
        for outcome in outcomes {
            match outcome {
                PaymentOutcome::Credited { .. } => report.credited += 1,
                PaymentOutcome::AlreadySeen { .. } => report.already_seen += 1,
                PaymentOutcome::OrderExpired { .. } => report.order_expired += 1,
                PaymentOutcome::Unmatched { .. } => report.unmatched += 1,
            }
        }
        Ok(())
    }
}
