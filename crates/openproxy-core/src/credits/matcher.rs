//! Payment matcher: assign one on-chain USDC transfer to a live order and
//! credit its balance, or mint the anonymous order's fresh key.
//!
//! Idempotency and correctness (the two properties money code must have):
//!
//! 1. **Each log counts once.** `matched_payments (tx_hash, log_index)` PK
//!    makes `apply_payment` idempotent across watcher restarts, re-scans and
//!    duplicate deliveries — the INSERT either happens or tells us the log
//!    was already processed. On top of that PK, the identity of a transfer is
//!    ALSO pinned by `(tx_hash, amount_units)`: a reorg can re-include the
//!    same transaction at a different log position, so a delivery of an
//!    already-processed `tx_hash` under a shifted `log_index` is treated as a
//!    replay, never as a second payment (double-credit root fix).
//! 2. **Each order pays once.** The CAS UPDATE
//!    `SET status='paid' WHERE id=? AND status='pending'` is the arbitrating
//!    instruction: N concurrent deliveries of the same amount, or even the
//!    same log replayed after a crash before the payment was recorded, all
//!    see 0 rows except exactly one caller. The credit (and the anonymous
//!    key mint) happen inside that caller's transaction, so a credited
//!    order can never be credited again by definition — the status guards it.
//! 3. **No partial states.** Either the payment is recorded, the order is
//!    paid and the balanced is credited (one commit), or nothing happened.

pub use super::delivery::{acknowledge_minted_key, reveal_minted_key_with_receipt};
use crate::api_keys;
use crate::error::Result;
use openproxy_db::secrets::MasterKey;
use openproxy_types::ids::ApiKeyId;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::Serialize;

/// Result of [`apply_payment`].
#[derive(Debug, Clone, Serialize)]
pub enum PaymentOutcome {
    /// This exact transfer was already consumed.
    AlreadySeen { tx_hash: String },
    /// A transfer to the collector that matches no live order. Stays in the
    /// wallet as an unmatched deposit for a human to resolve (settlement
    /// collision, late payment against an expired order, short beyond the
    /// configured tolerance, etc.).
    Unmatched { tx_hash: String, amount_units: i64 },
    /// Matched an order, but its payment window had already run out. The
    /// order stays `expired`; the deposit is recoverable via a manual
    /// adjustment.
    OrderExpired { order_code: String },
    /// Order paid and balance credited (or key minted for anonymous orders).
    Credited {
        order_code: String,
        api_key_id: i64,
        credited_units: i64,
        /// Plaintext key, present only for anonymous checkouts at mint time.
        minted_key: Option<String>,
        /// Micro-USDC actually received (may sit below the quoted amount by up
        /// to the configured tolerance: exchange withdrawal fees).
        received_units: i64,
    },
}

/// Inclusion coordinates from the verified chain block.
#[derive(Debug, Clone, Copy)]
pub struct PaymentBlock {
    pub number: i64,
    pub timestamp: i64,
}

impl PaymentBlock {
    /// Block coordinates stamped with the current UTC wall-clock timestamp.
    #[must_use]
    pub fn now(number: i64) -> Self {
        Self {
            number,
            timestamp: chrono::Utc::now().timestamp(),
        }
    }
}

/// Borrowed coordinates of one verified on-chain USDC `Transfer` log.
#[derive(Debug, Clone, Copy)]
pub struct PaymentTransfer<'a> {
    pub tx_hash: &'a str,
    pub log_index: i64,
    pub block: PaymentBlock,
    pub amount_units: i64,
    pub from_address: Option<&'a str>,
}

impl<'a> PaymentTransfer<'a> {
    /// Build a transfer stamped with the current UTC timestamp.
    #[must_use]
    pub fn now(
        tx_hash: &'a str,
        log_index: i64,
        block_number: i64,
        amount_units: i64,
        from_address: Option<&'a str>,
    ) -> Self {
        Self {
            tx_hash,
            log_index,
            block: PaymentBlock::now(block_number),
            amount_units,
            from_address,
        }
    }

    /// Borrow a [`PaymentInput`] as a [`PaymentTransfer`].
    #[must_use]
    pub fn from_input(input: &'a PaymentInput) -> Self {
        Self {
            tx_hash: &input.tx_hash,
            log_index: input.log_index,
            block: input.block,
            amount_units: input.amount_units,
            from_address: input.from_address.as_deref(),
        }
    }
}

/// Process one USDC `Transfer` log. See the module docs for the guarantees.
///
/// # Errors
/// - database failures;
/// - master-key crypto failures while minting an anonymous key.
pub fn apply_payment(
    conn: &Connection,
    master_key: &MasterKey,
    transfer: PaymentTransfer<'_>,
    tolerance_units: i64,
) -> Result<PaymentOutcome> {
    apply_payment_at(conn, master_key, transfer, tolerance_units)
}

/// Settle using the inclusion timestamp, not the watcher's processing time.
/// This preserves payments made during an outage without accepting old
/// transfers for newer orders that reused the same amount.
pub fn apply_payment_at(
    conn: &Connection,
    master_key: &MasterKey,
    transfer: PaymentTransfer<'_>,
    tolerance_units: i64,
) -> Result<PaymentOutcome> {
    // The pool serializes writers but does NOT start a SQL transaction.
    // Own the transaction here so every caller gets rollback on any failure.
    openproxy_db::error::with_busy_retry("apply_payment_at", || {
        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)
            .map_err(openproxy_db::error::map_db_error)?;
        let outcome = settle_and_record(&tx, master_key, transfer, tolerance_units)?;
        tx.commit().map_err(openproxy_db::error::map_db_error)?;
        Ok(outcome)
    })
}

/// One verified transfer, in chain order. Group settlement keeps FULL durability
/// while sharing the commit across transfers. No outcome escapes a failed commit.
pub struct PaymentInput {
    pub tx_hash: String,
    pub log_index: i64,
    pub block: PaymentBlock,
    pub amount_units: i64,
    pub from_address: Option<String>,
}

/// Apply a bounded group atomically. Any error rolls back the entire group;
/// replay is safe through the persistent (tx_hash, log_index) identity.
pub fn apply_payments_batch(
    conn: &Connection,
    master: &MasterKey,
    payments: &[PaymentInput],
    tolerance_units: i64,
) -> Result<Vec<PaymentOutcome>> {
    if payments.is_empty() {
        return Ok(Vec::new());
    }
    // A busy writer (a long usage drain, a checkpoint) must not surface as a
    // failed payment batch: the whole group retries with backoff. Replaying
    // is safe — `matched_payments` PK + the CAS make each payment land once,
    // and a rolled-back attempt wrote nothing.
    openproxy_db::error::with_busy_retry("apply_payments_batch", || {
        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)
            .map_err(openproxy_db::error::map_db_error)?;
        let mut outcomes = Vec::with_capacity(payments.len());
        for p in payments {
            outcomes.push(settle_and_record(
                &tx,
                master,
                PaymentTransfer::from_input(p),
                tolerance_units,
            )?);
        }
        tx.commit().map_err(openproxy_db::error::map_db_error)?;
        Ok(outcomes)
    })
}

/// Atomically apply a scanned range and persist its checkpoint. A stale
/// checkpoint rejects the entire range before any balance is written.
pub fn apply_payments_and_checkpoint(
    conn: &Connection,
    master: &MasterKey,
    payments: &[PaymentInput],
    tolerance_units: i64,
    previous: (i64, Option<&str>),
    next: (i64, &str),
) -> Result<Vec<PaymentOutcome>> {
    openproxy_db::error::with_busy_retry("apply_payments_and_checkpoint", || {
        let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)
            .map_err(openproxy_db::error::map_db_error)?;
        openproxy_db::credits_ledger::advance_watcher_checkpoint(
            &tx, previous.0, previous.1, next.0, next.1,
        )?;
        let outcomes = payments
            .iter()
            .map(|payment| {
                settle_and_record(
                    &tx,
                    master,
                    PaymentTransfer::from_input(payment),
                    tolerance_units,
                )
            })
            .collect::<Result<Vec<_>>>()?;
        tx.commit().map_err(openproxy_db::error::map_db_error)?;
        Ok(outcomes)
    })
}

fn settle_and_record(
    conn: &Connection,
    master_key: &MasterKey,
    transfer: PaymentTransfer<'_>,
    tolerance_units: i64,
) -> Result<PaymentOutcome> {
    let tx_hash = transfer.tx_hash.trim().to_ascii_lowercase();
    if tx_hash.is_empty() {
        return Err(crate::error::CoreError::Validation(
            "invalid payment coordinates".into(),
        ));
    }
    let normalized = PaymentTransfer {
        tx_hash: &tx_hash,
        ..transfer
    };
    let outcome = settle_payment(conn, master_key, normalized, tolerance_units)?;
    let (kind, code) = match &outcome {
        PaymentOutcome::Credited { order_code, .. } => ("credited", Some(order_code.as_str())),
        PaymentOutcome::Unmatched { .. } => ("unmatched", None),
        PaymentOutcome::OrderExpired { order_code } => ("unmatched", Some(order_code.as_str())),
        PaymentOutcome::AlreadySeen { .. } => ("", None),
    };
    if !kind.is_empty() {
        conn.execute(
            "UPDATE matched_payments SET outcome = ?1, order_id = \
            (SELECT id FROM credit_orders WHERE order_code = ?2) \
            WHERE tx_hash = ?3 AND log_index = ?4",
            rusqlite::params![kind, code, tx_hash, transfer.log_index],
        )
        .map_err(openproxy_db::error::map_db_error)?;
    }
    Ok(outcome)
}

struct PayableOrder {
    id: i64,
    code: String,
    key_id: Option<i64>,
    ttl_days: i64,
    tier_id: Option<i64>,
    credit_units: i64,
}

const PAYABLE_ORDER_COLS: &str = "id, order_code, api_key_id, ttl_days, tier_id, \
     COALESCE(credit_units, base_units), amount_units";

fn row_to_payable_order(row: &rusqlite::Row<'_>) -> rusqlite::Result<(PayableOrder, i64)> {
    Ok((
        PayableOrder {
            id: row.get(0)?,
            code: row.get(1)?,
            key_id: row.get(2)?,
            ttl_days: row.get(3)?,
            tier_id: row.get(4)?,
            credit_units: row.get(5)?,
        },
        row.get(6)?,
    ))
}

fn settle_payment(
    conn: &Connection,
    master_key: &MasterKey,
    transfer: PaymentTransfer<'_>,
    tolerance_units: i64,
) -> Result<PaymentOutcome> {
    let PaymentTransfer {
        tx_hash,
        log_index,
        block,
        amount_units,
        from_address,
    } = transfer;
    let tx_hash = tx_hash.trim().to_ascii_lowercase();
    let tx_hash = tx_hash.as_str();
    let block_number = block.number;
    if tx_hash.is_empty()
        || amount_units <= 0
        || block_number < 0
        || log_index < 0
        || block.timestamp <= 0
        || block.timestamp > 4_102_444_800
    {
        return Err(crate::error::CoreError::Validation(
            "invalid payment coordinates".into(),
        ));
    }
    let tolerance_units = tolerance_units.max(0);
    // 1. Reorg-stable identity: `(tx_hash, log_index)` is NOT stable across a
    //    chain reorg (the same transaction can be re-included at a different
    //    position in the replacement block), while `(tx_hash, amount_units)`
    //    identifies the same physical transfer. A delivery of an
    //    already-processed transfer under a shifted log_index is a replay —
    //    without this gate one real transfer could credit two orders.
    let reorg_replay: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM matched_payments \
             WHERE tx_hash = ?1 AND amount_units = ?2 AND log_index != ?3)",
            rusqlite::params![tx_hash, amount_units, log_index],
            |row| row.get(0),
        )
        .map_err(openproxy_db::error::map_db_error)?;
    if reorg_replay {
        tracing::warn!(
            %tx_hash,
            log_index,
            amount_units,
            "transfer already processed under a different log_index (reorg replay): not a new payment"
        );
        return Ok(PaymentOutcome::AlreadySeen {
            tx_hash: tx_hash.to_string(),
        });
    }
    // 1b. Idempotency gate: record the log. Already recorded → done.
    let inserted = conn
        .execute(
            "INSERT OR IGNORE INTO matched_payments \
                 (tx_hash, log_index, block_number, amount_units, from_address) \
             VALUES (?1, ?2, ?3, ?4, ?5)",
            rusqlite::params![tx_hash, log_index, block_number, amount_units, from_address],
        )
        .map_err(openproxy_db::error::map_db_error)?;
    if inserted == 0 {
        return Ok(PaymentOutcome::AlreadySeen {
            tx_hash: tx_hash.to_string(),
        });
    }

    // 2. Find the live order this payment pays. Exact amount first (the common
    //    path: the buyer reproduced the quoted jitter to the micro-unit — the
    //    live-amount unique index makes that match unambiguous), then the
    //    tolerance path: a custodial exchange deducts its withdrawal fee from
    //    the sent amount, so a $5 transfer can land as 4.80. A short payment
    //    is only credited when exactly ONE live order sits inside the
    //    configured window: with two candidates the fee reorders distances
    //    (4.809 is closer to 5.004 than to 5.009) and picking one would guess
    //    which buyer sent it — that deposit stays unmatched for a human. The
    //    acceptance window uses the same grace constant as order allocation so
    //    a payment can never match an order that the allocator already
    //    considers closed.
    let grace = format!("+{} seconds", super::orders::CONFIRMATION_GRACE_SECS);
    let exact: Option<(PayableOrder, i64)> = conn
        .query_row(
            &format!(
                "SELECT {PAYABLE_ORDER_COLS} FROM credit_orders \
                 WHERE amount_units = ?1 AND status IN ('pending', 'expired') \
                   AND created_at <= datetime(?2, 'unixepoch') \
                   AND datetime(expires_at, ?3) >= datetime(?2, 'unixepoch') \
                   AND (SELECT COUNT(*) FROM credit_orders c WHERE c.amount_units = ?1 \
                        AND c.status != 'cancelled' \
                        AND c.created_at <= datetime(?2, 'unixepoch') \
                        AND datetime(c.expires_at, ?3) >= datetime(?2, 'unixepoch')) = 1"
            ),
            rusqlite::params![amount_units, block.timestamp, grace],
            row_to_payable_order,
        )
        .optional()
        .map_err(openproxy_db::error::map_db_error)?;
    // Block fallthrough to `near` if ANY non-cancelled order (including paid/minted
    // or an exact collision) already occupies `amount_units` in the acceptance window.
    if exact.is_none() {
        let exact_non_cancelled: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM credit_orders \
                 WHERE amount_units = ?1 AND status != 'cancelled' \
                   AND created_at <= datetime(?2, 'unixepoch') \
                   AND datetime(expires_at, ?3) >= datetime(?2, 'unixepoch')",
                rusqlite::params![amount_units, block.timestamp, grace],
                |row| row.get(0),
            )
            .map_err(openproxy_db::error::map_db_error)?;
        if exact_non_cancelled > 0 {
            tracing::warn!(
                %tx_hash,
                amount_units,
                block_number,
                exact_non_cancelled,
                "exact-amount payment blocked by existing non-cancelled order(s): refusing tolerance fallthrough"
            );
            return Ok(PaymentOutcome::Unmatched {
                tx_hash: tx_hash.to_string(),
                amount_units,
            });
        }
    }
    // An exact, unambiguous match wins by contract. Otherwise the tolerance path
    // requires TOTAL non-cancelled orders (including paid/minted) within tolerance
    // and the acceptance window to be exactly 1 before crediting that single live order.
    let mut near_non_cancelled: i64 = 0;
    let near = if exact.is_none() {
        near_non_cancelled = conn
            .query_row(
                "SELECT COUNT(*) FROM credit_orders \
                 WHERE status != 'cancelled' \
                   AND ABS(amount_units - ?1) <= ?4 \
                   AND created_at <= datetime(?2, 'unixepoch') \
                   AND datetime(expires_at, ?3) >= datetime(?2, 'unixepoch')",
                rusqlite::params![amount_units, block.timestamp, grace, tolerance_units],
                |row| row.get(0),
            )
            .map_err(openproxy_db::error::map_db_error)?;
        if near_non_cancelled == 1 {
            conn.query_row(
                &format!(
                    "SELECT {PAYABLE_ORDER_COLS} FROM credit_orders \
                     WHERE status IN ('pending', 'expired') \
                       AND ABS(amount_units - ?1) <= ?4 \
                       AND ABS(amount_units - ?1) > 0 \
                       AND created_at <= datetime(?2, 'unixepoch') \
                       AND datetime(expires_at, ?3) >= datetime(?2, 'unixepoch')"
                ),
                rusqlite::params![amount_units, block.timestamp, grace, tolerance_units],
                row_to_payable_order,
            )
            .optional()
            .map_err(openproxy_db::error::map_db_error)?
        } else {
            None
        }
    } else {
        None
    };
    let had_exact = exact.is_some();
    let had_candidates = near_non_cancelled > 0;
    let chosen: Option<(PayableOrder, i64)> = match exact {
        Some(hit) => Some(hit),
        None => {
            if near_non_cancelled > 1 {
                tracing::warn!(
                    %tx_hash,
                    amount_units,
                    block_number,
                    candidates = near_non_cancelled,
                    "ambiguous short payment near several non-cancelled orders: no order credited"
                );
                None
            } else {
                near
            }
        }
    };
    let Some((payable, quoted_units)) = chosen else {
        if !had_exact && !had_candidates {
            tracing::warn!(
                %tx_hash,
                amount_units,
                block_number,
                "unmatched USDC transfer to collector: no live order within tolerance"
            );
        }
        return Ok(PaymentOutcome::Unmatched {
            tx_hash: tx_hash.to_string(),
            amount_units,
        });
    };
    let PayableOrder {
        id: order_id,
        code: order_code,
        key_id: api_key_id,
        ttl_days,
        tier_id,
        credit_units,
    } = payable;
    let short_units = quoted_units.saturating_sub(amount_units);

    if let Some(existing) = api_key_id
        && crate::api_keys::crud::get_by_id(conn, ApiKeyId(existing))?.is_none()
    {
        tracing::error!(%tx_hash, %order_code, existing, "payment target was deleted; deposit requires operator review");
        return Ok(PaymentOutcome::Unmatched {
            tx_hash: tx_hash.into(),
            amount_units,
        });
    }
    let tier = tier_id
        .map(|id| crate::credits::tiers::get(conn, id))
        .transpose()?
        .flatten();
    if tier_id.is_some() && tier.is_none() {
        tracing::error!(%tx_hash, %order_code, "paid plan was deleted; deposit requires operator review");
        return Ok(PaymentOutcome::Unmatched {
            tx_hash: tx_hash.into(),
            amount_units,
        });
    }
    // Compute prorated credit BEFORE flipping the order: a 0-unit prorated
    // payment must never mark an order paid/minted or apply a paid tier.
    let credited_units = if quoted_units <= 0 {
        0
    } else {
        openproxy_db::credits_ledger::prorated_credit_units(
            credit_units,
            amount_units,
            quoted_units,
        )
    };
    if quoted_units <= 0 || credited_units <= 0 {
        tracing::warn!(
            %tx_hash,
            %order_code,
            amount_units,
            quoted_units,
            credited_units,
            "prorated credit resolved to zero units; leaving order unpaid for operator review"
        );
        return Ok(PaymentOutcome::Unmatched {
            tx_hash: tx_hash.to_string(),
            amount_units,
        });
    }

    // 3. CAS: exactly one concurrent caller can flip pending/expired→paid.
    // A payment broadcast before the deadline but confirmed after it still
    // credits (10-minute grace): money received for an issued order must
    // never strand in the collector.
    let flipped = conn
        .execute(
            "UPDATE credit_orders SET status = 'paid', tx_hash = ?1, block_number = ?2, \
             paid_at = datetime('now') \
             WHERE id = ?3 AND status IN ('pending', 'expired')",
            rusqlite::params![tx_hash, block_number, order_id],
        )
        .map_err(openproxy_db::error::map_db_error)?;
    if flipped == 0 {
        return Ok(PaymentOutcome::OrderExpired { order_code });
    }

    // 4. Anonymous checkout: mint the buyer's key now. The plaintext is
    //    encrypted at rest (reveal-once, survives restarts) and the order
    //    moves to `minted`; session-bound orders just credit the tenant key.
    let mut minted_key: Option<String> = None;
    let final_key_id;
    match api_key_id {
        Some(existing) => final_key_id = existing,
        None => {
            let created_by = format!("credits-checkout:{order_code}");
            let input = api_keys::models::CreateApiKeyInput {
                label: Some(format!("Checkout {order_code}")),
                scopes: vec!["chat".into()],
                allowed_models: None,
                allowed_combos: None,
                blacklisted_providers: None,
                allowed_providers: None,
                blacklisted_models: None,
                only_whitelisted: false,
                zdr: false,
                expires_at: None,
            };
            let (key, plaintext) = api_keys::crud::create(conn, input, &created_by)?;
            final_key_id = key.id.0;
            minted_key = Some(plaintext.clone());
            let blob = master_key.encrypt(&plaintext)?;
            conn.execute(
                "UPDATE credit_orders SET minted_key_encrypted = ?1, status = 'minted', \
                 minted_at = datetime('now'), api_key_id = ?3 \
                 WHERE id = ?2",
                rusqlite::params![blob, order_id, final_key_id],
            )
            .map_err(openproxy_db::error::map_db_error)?;
        }
    }
    let key_id = ApiKeyId(final_key_id);

    if let Some(tier) = &tier {
        let previous: Option<i64> = conn
            .query_row(
                "SELECT tier_id FROM api_keys WHERE id = ?1",
                [key_id.0],
                |r| r.get(0),
            )
            .map_err(openproxy_db::error::map_db_error)?;
        conn.execute(
            "UPDATE credit_transactions SET status = 'expired' \
             WHERE api_key_id = ?1 AND status = 'active' \
               AND (kind = 'grant' OR ?2 IS NOT ?3)",
            rusqlite::params![key_id.0, previous, tier.id],
        )
        .map_err(openproxy_db::error::map_db_error)?;
    }
    // 5. Credit the balance. A leveraged plan credits more than it charged
    //    (credit_units > amount minus jitter); 1:1 plans credit the price.
    //    ROOT FIX (fee-tolerance abuse): the tolerance exists to RECOGNIZE a
    //    transfer short by an exchange fee, not to grant free credit — every
    //    buyer can deliberately send `quoted - tolerance`, so a short payment
    //    credits PRO RATA what it actually paid and an overpay never credits
    //    more than the plan promises. Exact payments are unaffected
    //    (`received == quoted` credits the full amount).
    crate::credits::ledger::credit_topup(
        conn,
        key_id,
        order_id,
        credited_units,
        ttl_days,
        tx_hash,
    )?;

    // 5b. Shaping contract: a plan purchase applies the tier's allowlists +
    //     quota caps and LINKS the key to the tier (future plan edits
    //     propagate to every linked key). The paid order must leave the key
    //     shaped exactly like the plan that was bought.
    if let Some(tier) = tier {
        crate::credits::tiers::apply_to_key_forced(
            conn,
            key_id,
            &crate::credits::tiers::tier_own_config(&tier),
        )?;
        crate::credits::tiers::set_key_tier(conn, key_id, Some(tier.id))?;
    }

    tracing::info!(
        %tx_hash,
        order_code = %order_code,
        credited_units,
        promised_units = credit_units,
        quoted_units,
        received_units = amount_units,
        short_units,
        key_id = final_key_id,
        "top-up credited"
    );
    Ok(PaymentOutcome::Credited {
        order_code,
        api_key_id: final_key_id,
        credited_units,
        minted_key,
        received_units: amount_units,
    })
}
