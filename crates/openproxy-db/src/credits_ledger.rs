//! Prepaid credits ledger (SQL layer).
//!
//! Single source of truth for balance arithmetic, shared by the payment
//! matcher (`openproxy-core::credits`) and the spend hook
//! (`db::cost::mark_client_response`). All amounts are integer micro-USDC
//! (`1e-6 USD`) — no floats inside the ledger.
//!
//! Balance invariant: `balance(key) == SUM(remaining_units)` over rows with
//! `status='active' AND (expires_at IS NULL OR expires_at > now)`. Spend
//! decrements top-up lots FIFO by expiry inside one immediate transaction;
//! a lot drained to zero becomes `exhausted`, a lot past its expiry becomes
//! `expired` with its remaining recorded as what died (no refunds).

use openproxy_types::CoreError;
use std::sync::atomic::{AtomicU64, Ordering};

use rusqlite::{Connection, OptionalExtension, params};

static LEDGER_SPEND_EPOCH: AtomicU64 = AtomicU64::new(0);

/// Monotonic counter bumped whenever [`record_spend`] debits units.
/// Consumers caching spend snapshots (e.g. `api_key_quotas`) compare against
/// this epoch to invalidate stale entries immediately on spend.
#[must_use]
pub fn spend_epoch() -> u64 {
    LEDGER_SPEND_EPOCH.load(Ordering::Acquire)
}
use serde::Serialize;

/// Distinct sold identities: every `customer` key is one registration
/// (checkout-created or plan-granted). The registration quota
/// (`credits_registration_quota` in `app_config`) compares against this
/// count — it is the "registrados" figure the dashboard shows.
///
/// # Errors
/// Propagates DB failures.
pub fn count_customer_keys(conn: &Connection) -> openproxy_types::Result<i64> {
    let mut stmt = conn
        .prepare_cached("SELECT COUNT(*) FROM api_keys WHERE kind = 'customer'")
        .map_err(crate::error::map_db_error)?;
    stmt.query_row([], |row| row.get(0))
        .map_err(crate::error::map_db_error)
}

/// Effective balance in micro-USDC units.
///
/// # Errors
/// Propagates DB failures.
/// Shared SQL predicate for active, unexpired credit lots of `api_key_id = ?1`.
macro_rules! active_lot_where {
    () => {
        "api_key_id = ?1 AND status = 'active' AND kind IN ('topup', 'adjust', 'grant')          AND (expires_at IS NULL OR expires_at > datetime('now'))"
    };
}

pub const ACTIVE_LOT_WHERE: &str = active_lot_where!();

pub fn balance_units(conn: &Connection, api_key_id: i64) -> openproxy_types::Result<i64> {
    let mut stmt = conn
        .prepare_cached(concat!(
            "SELECT COALESCE(SUM(remaining_units), 0) FROM credit_transactions WHERE ",
            active_lot_where!()
        ))
        .map_err(crate::error::map_db_error)?;
    stmt.query_row(params![api_key_id], |row| row.get(0))
        .map_err(crate::error::map_db_error)
}

/// Whether the key carries at least one ledger entry, i.e. is governed by
/// the prepaid balance instead of being free/unlimited.
///
/// # Errors
/// Propagates DB failures.
pub fn is_credit_based(conn: &Connection, api_key_id: i64) -> openproxy_types::Result<bool> {
    let mut stmt = conn
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM credit_transactions WHERE api_key_id = ?1)")
        .map_err(crate::error::map_db_error)?;
    let exists: bool = stmt
        .query_row(params![api_key_id], |row| row.get(0))
        .optional()
        .map_err(crate::error::map_db_error)?
        .unwrap_or(false);
    Ok(exists)
}

/// Consume `cost_units` from the key's balance, FIFO by expiry.
///
/// Runs inside one immediate transaction (or a `SAVEPOINT` when joining a
/// caller-owned transaction): the lot decrements and the status transitions
/// are atomic, and any failure rolls back cleanly.
///
/// # Errors
/// - [`CoreError::InsufficientCredits`] when the effective balance cannot
///   cover the cost (nothing is consumed).
/// - Propagates DB failures.
pub fn record_spend(
    conn: &Connection,
    api_key_id: i64,
    cost_units: i64,
) -> openproxy_types::Result<i64> {
    if cost_units <= 0 {
        return Ok(0);
    }
    crate::immediate_transaction(conn, |tx| {
        // Fetch ALL active, unexpired lots (including negative `adjust` clawback
        // rows) in one query so the net balance matches `balance_units` exactly,
        // with saturated arithmetic to avoid overflow on extreme values.
        let lots: Vec<(i64, i64)> = {
            let mut stmt = tx
                .prepare_cached(concat!(
                    "SELECT id, remaining_units FROM credit_transactions WHERE ",
                    active_lot_where!(),
                    " AND remaining_units != 0 ORDER BY (expires_at IS NULL), expires_at ASC, id ASC"
                ))
                .map_err(crate::error::map_db_error_ctx("fetch active credit lots for spend"))?;
            let rows = stmt
                .query_map(
                    params![api_key_id],
                    |row| crate::map_row_tuple!(row => ((0, i64), (1, i64))),
                )
                .map_err(crate::error::map_db_error_ctx(
                    "fetch active credit lots for spend",
                ))?;
            rows.map(|r| {
                r.map_err(crate::error::map_db_error_ctx(
                    "fetch active credit lots for spend",
                ))
            })
            .collect::<openproxy_types::Result<Vec<_>>>()?
        };

        let balance: i64 = lots
            .iter()
            .fold(0i64, |acc, &(_, remaining)| acc.saturating_add(remaining));

        // LAST-DRAW: charge whatever positive net balance the key still holds
        // after accounting for any negative clawback lots.
        let cost_units = cost_units.min(balance.max(0));
        if cost_units <= 0 {
            return Ok(0);
        }

        let mut update_stmt = tx
            .prepare_cached(
                "UPDATE credit_transactions SET remaining_units = ?1, status = ?2 WHERE id = ?3",
            )
            .map_err(crate::error::map_db_error)?;
        let mut need = cost_units;
        for (id, remaining) in lots {
            if need == 0 {
                break;
            }
            if remaining <= 0 {
                continue;
            }
            let take = remaining.min(need);
            let new_remaining = remaining - take;
            let new_status = if new_remaining == 0 {
                "exhausted"
            } else {
                "active"
            };
            update_stmt
                .execute(params![new_remaining, new_status, id])
                .map_err(crate::error::map_db_error)?;
            need -= take;
        }

        if need > 0 {
            return Err(CoreError::InsufficientCredits {
                balance_usd: balance as f64 / 1_000_000.0,
            });
        }
        LEDGER_SPEND_EPOCH.fetch_add(1, Ordering::Release);
        Ok(cost_units)
    })
}

/// Kill expired lots: `active` rows past their `expires_at` become `expired`
/// (their `remaining_units` is left as the historical record of what died).
/// Returns the number of rows transitioned.
///
/// # Errors
/// Propagates DB failures.
pub fn expire_due(conn: &Connection) -> openproxy_types::Result<usize> {
    let mut stmt = conn
        .prepare_cached(
            "UPDATE credit_transactions SET status = 'expired' \
             WHERE status = 'active' AND expires_at IS NOT NULL \
               AND expires_at <= datetime('now')",
        )
        .map_err(crate::error::map_db_error)?;
    stmt.execute([]).map_err(crate::error::map_db_error)
}

/// Last block fully scanned by the watcher.
///
/// # Errors
/// Propagates DB failures.
pub fn last_scanned_block(conn: &Connection) -> openproxy_types::Result<i64> {
    let mut stmt = conn
        .prepare_cached("SELECT last_scanned_block FROM credits_watcher_state WHERE id = 1")
        .map_err(crate::error::map_db_error)?;
    stmt.query_row([], |row| row.get(0))
        .map_err(crate::error::map_db_error)
}

/// Read the persisted cursor and its canonical block hash (NULL for legacy cursors).
///
/// # Errors
/// Propagates DB failures.
pub fn watcher_checkpoint(conn: &Connection) -> openproxy_types::Result<(i64, Option<String>)> {
    let mut stmt = conn
        .prepare_cached(
            "SELECT last_scanned_block, last_scanned_hash FROM credits_watcher_state WHERE id = 1",
        )
        .map_err(crate::error::map_db_error)?;
    stmt.query_row([], |r| crate::map_row_tuple!(r => (0, 1)))
        .map_err(crate::error::map_db_error)
}

/// Advance the checkpoint only from the snapshot the watcher read.
///
/// # Errors
/// Rejects empty hashes, non-increasing heights, or stale snapshots.
pub fn advance_watcher_checkpoint(
    conn: &Connection,
    prev: i64,
    prev_hash: Option<&str>,
    next: i64,
    hash: &str,
) -> openproxy_types::Result<()> {
    if hash.trim().is_empty() {
        return Err(CoreError::Database {
            message: "checkout watcher checkpoint hash must be non-empty".into(),
            source: None,
        });
    }
    if next <= prev {
        return Err(CoreError::Database {
            message: "checkout watcher checkpoint must advance strictly forward".into(),
            source: None,
        });
    }
    let mut stmt = conn
        .prepare_cached(
            "UPDATE credits_watcher_state SET last_scanned_block = ?3, last_scanned_hash = ?4, updated_at = datetime('now') WHERE id = 1 AND last_scanned_block = ?1 AND last_scanned_hash IS ?2 AND ?3 > ?1",
        )
        .map_err(crate::error::map_db_error)?;
    let rows = stmt
        .execute(params![prev, prev_hash, next, hash])
        .map_err(crate::error::map_db_error)?;
    if rows != 1 {
        return Err(CoreError::Database {
            message: "checkout watcher checkpoint changed before commit".into(),
            source: None,
        });
    }
    Ok(())
}

/// Persist the last scanned block (monotonic, non-negative, and only while no
/// canonical block hash has been anchored yet).
///
/// # Errors
/// Rejects negative blocks, cursor regressions, or overwriting a hashed checkpoint.
pub fn set_last_scanned_block(conn: &Connection, block: i64) -> openproxy_types::Result<()> {
    if block < 0 {
        return Err(CoreError::Database {
            message: "credits_watcher_state.last_scanned_block must be non-negative".into(),
            source: None,
        });
    }
    let mut stmt = conn
        .prepare_cached(
            "UPDATE credits_watcher_state SET last_scanned_block = ?1, last_scanned_hash = NULL, updated_at = datetime('now') WHERE id = 1 AND ?1 >= last_scanned_block AND last_scanned_hash IS NULL",
        )
        .map_err(crate::error::map_db_error)?;
    let rows = stmt
        .execute(params![block])
        .map_err(crate::error::map_db_error)?;
    if rows != 1 {
        return Err(CoreError::Database {
            message: "checkout watcher cursor cannot regress or overwrite a hashed checkpoint"
                .into(),
            source: None,
        });
    }
    Ok(())
}

/// Result of the periodic ledger self-audit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReconcileReport {
    pub paid_orders: i64,
    pub topup_rows: i64,
    /// Sum of promised credit over paid/minted orders (micro-USDC).
    pub credited_expected_units: i64,
    /// Sum of `amount_units` over topup ledger rows (micro-USDC).
    pub credited_actual_units: i64,
    /// Orders marked paid/minted without a ledger row, or ledger rows
    /// without a paid/minted order. Non-zero means corruption: a credit
    /// appeared or vanished outside the matcher's transaction.
    pub orphans: i64,
    /// ROOT FIX (blind spot, audit A6-05): `balance_units` also sums
    /// `adjust` and `grant` rows, but the audit only looked at `topup`
    /// rows — an operator-granted (or directly injected) balance was
    /// invisible to the self-audit. The totals are now part of the report
    /// so any adjust/grant activity is visible in the periodic CRITICAL
    /// check instead of silently passing as 'consistent'.
    pub adjust_rows: i64,
    pub adjust_units: i64,
    pub grant_rows: i64,
    pub grant_units: i64,
}

impl ReconcileReport {
    #[must_use]
    pub fn is_consistent(&self) -> bool {
        self.orphans == 0
            && self.paid_orders == self.topup_rows
            && self.credited_expected_units == self.credited_actual_units
    }
}

/// Credit actually owed for a payment, pro-rated to what was received.
///
/// Root fix for the fee-tolerance discount: the tolerance window exists to
/// RECOGNIZE a transfer short by an exchange withdrawal fee, not to grant
/// free credit. A short payment credits `credit × received / quoted`
/// (integer, truncating), an exact payment credits the full promise and an
/// overpayment never credits more than the plan promises.
///
/// All amounts are micro-USDC; the multiplication is done in `i128` so no
/// realistic ledger value can overflow.
#[must_use]
pub fn prorated_credit_units(credit_units: i64, received_units: i64, quoted_units: i64) -> i64 {
    let credit = credit_units.max(0);
    if quoted_units <= 0 {
        return credit;
    }
    let received = received_units.max(0);
    if received >= quoted_units {
        return credit;
    }
    let prorated = (i128::from(credit) * i128::from(received)) / i128::from(quoted_units);
    let prorated = i64::try_from(prorated).unwrap_or(i64::MAX);
    prorated.clamp(0, credit)
}

/// Verify the ledger invariant: every paid/minted order maps to exactly one
/// topup ledger row and the credited totals match to the micro-unit.
/// Called periodically by the expiry service; any mismatch is a CRITICAL
/// (money appeared or vanished outside the matcher's CAS transaction).
///
/// The expected credit of an order is the PRO-RATED amount the matcher owed
/// for the transfer that paid it (see [`prorated_credit_units`]): the order
/// row keeps the promised credit, while the ledger row stores what the buyer
/// actually received credit for. Legacy orders without a `matched_payments`
/// row are checked against the promised amount.
///
/// # Errors
/// Propagates DB failures.
pub fn reconcile(conn: &Connection) -> openproxy_types::Result<ReconcileReport> {
    let mut paid_orders: i64 = 0;
    let mut credited_expected: i64 = 0;
    let mut orphans: i64 = 0;
    {
        // Stream paid/minted orders joined to their matched payment and topup
        // ledger row in a single query — no intermediate Vec and no N+1.
        let mut stmt = conn
            .prepare_cached(
                "SELECT o.amount_units, COALESCE(o.credit_units, o.base_units), o.api_key_id, \
                        (SELECT mp.amount_units FROM matched_payments mp \
                         WHERE mp.order_id = o.id OR (mp.order_id IS NULL AND mp.tx_hash = o.tx_hash) \
                         LIMIT 1), \
                        ct.amount_units, ct.remaining_units, ct.api_key_id \
                 FROM credit_orders o \
                 LEFT JOIN credit_transactions ct \
                   ON ct.id = (SELECT id FROM credit_transactions \
                               WHERE order_id = o.id AND kind = 'topup' LIMIT 1) \
                 WHERE o.status IN ('paid', 'minted')",
            )
            .map_err(crate::error::map_db_error)?;
        let mut rows = stmt.query([]).map_err(crate::error::map_db_error)?;
        while let Some(row) = rows.next().map_err(crate::error::map_db_error)? {
            paid_orders += 1;
            let quoted_units: i64 = row.get(0).map_err(crate::error::map_db_error)?;
            let promised_units: i64 = row.get(1).map_err(crate::error::map_db_error)?;
            let order_key_id: Option<i64> = row.get(2).map_err(crate::error::map_db_error)?;
            let received: Option<i64> = row.get(3).map_err(crate::error::map_db_error)?;
            let expected = match received {
                Some(recv) => prorated_credit_units(promised_units, recv, quoted_units),
                None => promised_units,
            };
            credited_expected += expected;
            let ct_amount: Option<i64> = row.get(4).map_err(crate::error::map_db_error)?;
            match ct_amount {
                Some(amount) => {
                    let remaining: i64 = row.get(5).map_err(crate::error::map_db_error)?;
                    let row_key_id: Option<i64> = row.get(6).map_err(crate::error::map_db_error)?;
                    if amount != expected
                        || row_key_id != order_key_id
                        || remaining < 0
                        || remaining > amount
                    {
                        orphans += 1;
                    }
                }
                None => orphans += 1,
            }
        }
    }

    let kind_totals: Vec<(String, i64, i64)> = crate::db_query_all!(
        conn,
        "SELECT kind, COUNT(*), COALESCE(SUM(amount_units), 0)          FROM credit_transactions          WHERE kind IN ('topup', 'adjust', 'grant')          GROUP BY kind",
        [],
        |row| crate::map_row_tuple!(row => ((0, String), (1, i64), (2, i64))),
        "reconcile credit_transactions totals by kind"
    )?;
    let (mut topup_rows, mut credited_actual) = (0i64, 0i64);
    let (mut adjust_rows, mut adjust_units) = (0i64, 0i64);
    let (mut grant_rows, mut grant_units) = (0i64, 0i64);
    for (kind, count, sum) in kind_totals {
        match kind.as_str() {
            "topup" => (topup_rows, credited_actual) = (count, sum),
            "adjust" => (adjust_rows, adjust_units) = (count, sum),
            "grant" => (grant_rows, grant_units) = (count, sum),
            _ => {}
        }
    }
    let orphan_rows: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM credit_transactions t \
             LEFT JOIN credit_orders o ON o.id = t.order_id \
             WHERE t.kind = 'topup' AND (o.id IS NULL OR o.status NOT IN ('paid', 'minted'))",
            [],
            |row| row.get(0),
        )
        .map_err(crate::error::map_db_error)?;
    Ok(ReconcileReport {
        paid_orders,
        topup_rows,
        credited_expected_units: credited_expected,
        credited_actual_units: credited_actual,
        orphans: orphans + orphan_rows,
        adjust_rows,
        adjust_units,
        grant_rows,
        grant_units,
    })
}

/// One row of the buyer-facing transaction history.
#[derive(Debug, Clone, Serialize)]
pub struct CreditTxRow {
    pub kind: String,
    pub amount_units: i64,
    pub remaining_units: i64,
    pub tx_hash: Option<String>,
    pub status: String,
    pub order_code: Option<String>,
    pub created_at: String,
}

/// Transaction history for one key, newest first. `tx_hash` is the pointer
/// into the Base chain explorer; `order_code` links a topup back to its
/// checkout order.
///
/// # Errors
/// Propagates DB failures.
pub fn list_transactions(
    conn: &Connection,
    api_key_id: i64,
    limit: i64,
) -> openproxy_types::Result<Vec<CreditTxRow>> {
    crate::db_query_all!(
        conn,
        "SELECT t.kind, t.amount_units, t.remaining_units, t.tx_hash, t.status,          o.order_code, t.created_at          FROM credit_transactions t LEFT JOIN credit_orders o ON o.id = t.order_id          WHERE t.api_key_id = ?1 ORDER BY t.created_at DESC, t.id DESC LIMIT ?2",
        rusqlite::params![api_key_id, limit],
        |row| {
            crate::map_row_struct!(
                row,
                CreditTxRow {
                    kind: 0,
                    amount_units: 1,
                    remaining_units: 2,
                    tx_hash: 3,
                    status: 4,
                    order_code: 5,
                    created_at: 6,
                }
            )
        },
        "list credit transactions"
    )
}

/// One active credit lot (a top-up with its own expiry).
#[derive(Debug, Clone, Serialize)]
pub struct CreditLot {
    pub remaining_units: i64,
    pub expires_at: Option<String>,
    pub created_at: String,
}

/// Active lots for one key, soonest expiry first (FIFO consumption order).
///
/// # Errors
/// Propagates DB failures.
pub fn active_lots(conn: &Connection, api_key_id: i64) -> openproxy_types::Result<Vec<CreditLot>> {
    crate::db_query_all!(
        conn,
        concat!(
            "SELECT remaining_units, expires_at, created_at FROM credit_transactions WHERE ",
            active_lot_where!(),
            " ORDER BY (expires_at IS NULL), expires_at ASC, id ASC"
        ),
        rusqlite::params![api_key_id],
        |row| {
            crate::map_row_struct!(
                row,
                CreditLot {
                    remaining_units: 0,
                    expires_at: 1,
                    created_at: 2,
                }
            )
        },
        "list active credit lots"
    )
}
