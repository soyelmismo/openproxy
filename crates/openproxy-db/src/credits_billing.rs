//! Exactly-once debit for billable usage rows, shared by insert and callbacks.
#[cfg(feature = "payments")]
use crate::error::map_db_error;
#[cfg(feature = "payments")]
use openproxy_types::Result;
use rusqlite::Connection;
#[cfg(feature = "payments")]
use rusqlite::OptionalExtension;

pub(crate) use crate::immediate_transaction as transaction;

/// Convert a USD cost to billable integer micro-USDC (`1e-6 USD`), rounding up
/// with a floor of 1 micro-USDC for any finite positive cost, and capping at
/// `i64::MAX`. Non-positive or non-finite values yield `0`.
///
/// Rounding up prevents a rounding-to-zero bypass where sub-0.5-micro-USD
/// requests (`0 < cost_usd < 0.0000005`) would otherwise debit `0` units and
/// allow unlimited free usage against a minimal balance.
#[cfg(feature = "payments")]
pub(crate) fn usd_to_micro_units_ceil(cost_usd: f64) -> i64 {
    if !cost_usd.is_finite() || cost_usd <= 0.0 {
        return 0;
    }
    let scaled = (cost_usd * 1_000_000.0).ceil();
    if !scaled.is_finite() || scaled >= i64::MAX as f64 {
        return i64::MAX;
    }
    (scaled as i64).max(1)
}

/// Caller owns the transaction. A paid response may exhaust, but never leave
/// a positive balance on an overrun: otherwise oversize requests are free forever.
///
/// Returns the amount **actually debited**, in micro-USD, or `None` when no
/// debit was attempted for this row (not billable, already marked, no key, zero
/// cost). The value is what the ledger moved — clamped to the live balance, and
/// `0` for a key that holds no prepaid credits — so it, not `cost_usd`, is the
/// only amount the dashboard may call "charged". It is written to
/// `usage.charged_units` in this same transaction as the marker, so a row can
/// never claim a debit without its amount.
#[cfg(feature = "payments")]
pub(crate) fn debit_usage(conn: &Connection, usage_id: i64) -> Result<Option<i64>> {
    let row: Option<(i64, f64)> = conn
        .query_row(
            "SELECT api_key_id, cost_usd FROM usage \
         WHERE id = ?1 AND client_response = 1 AND credits_debited = 0 \
           AND api_key_id IS NOT NULL AND cost_usd > 0",
            [usage_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
        .map_err(map_db_error)?;
    let Some((key, cost_usd)) = row else {
        return Ok(None);
    };
    let cost = usd_to_micro_units_ceil(cost_usd);
    // Zero is a real answer ("nothing was charged"), not a missing one: a key
    // that is not credit-based and an exhausted balance both land here.
    let mut charged = 0i64;
    if crate::credits_ledger::is_credit_based(conn, key)? {
        let balance = crate::credits_ledger::balance_units(conn, key)?;
        let debit = cost.min(balance).max(0);
        if debit > 0 {
            // The ledger clamps again and returns what it consumed; that is
            // the amount that actually left the balance.
            charged = crate::credits_ledger::record_spend(conn, key, debit)?;
        }
        if cost > balance {
            tracing::warn!(
                api_key_id = key,
                cost_units = cost,
                balance_units = balance,
                charged_units = charged,
                "credit overrun: remaining balance exhausted; further prepaid requests denied"
            );
        }
    }
    conn.execute(
        "UPDATE usage SET credits_debited = 1, charged_units = ?2 WHERE id = ?1",
        rusqlite::params![usage_id, charged],
    )
    .map_err(map_db_error)?;
    Ok(Some(charged))
}

/// Payments-disabled build: usage rows are recorded (and priced, for
/// analytics) but nothing debits a credit balance, because no credit tables
/// exist and no key is credit-based. `None` keeps `charged_units` NULL and the
/// marker clear, which the API reports as "not charged" — the truth for a build
/// that has no money at all.
#[cfg(not(feature = "payments"))]
pub(crate) fn debit_usage(_conn: &Connection, _usage_id: i64) -> Option<i64> {
    None
}

#[cfg(all(test, feature = "payments"))]
#[path = "../tests/unit/credits_billing.rs"]
mod tests;
