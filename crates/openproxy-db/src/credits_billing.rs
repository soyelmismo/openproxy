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
/// Returns `true` when `api_key_id` has an active 5h or ISO-week quota cap that
/// is already reached by prior non-overflow billable usage rows (excluding `usage_id`).
#[cfg(feature = "payments")]
pub(crate) fn plan_quota_window_exhausted(
    conn: &Connection,
    api_key_id: i64,
    exclude_usage_id: i64,
) -> Result<bool> {
    use chrono::{Datelike, Duration, Utc};
    let row: Option<(Option<f64>, Option<f64>, Option<String>, i64)> = {
        let mut stmt = conn
            .prepare_cached(
                "SELECT weekly_usd_cap, five_hour_usd_cap, five_hour_started_at, \
                        five_hour_started_at IS NOT NULL \
                          AND five_hour_started_at > datetime('now', '-5 hours') \
                 FROM api_key_quotas WHERE api_key_id = ?1",
            )
            .map_err(map_db_error)?;
        stmt.query_row([api_key_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))
            .optional()
            .map_err(map_db_error)?
    };
    let Some((weekly_cap, five_hour_cap, anchor, anchor_live)) = row else {
        return Ok(false);
    };
    if let Some(cap) = weekly_cap {
        let today = Utc::now().date_naive();
        let days_from_monday = today.weekday().num_days_from_monday() as i64;
        let week_start = (today - Duration::days(days_from_monday))
            .and_time(chrono::NaiveTime::MIN)
            .format("%Y-%m-%d %H:%M:%S")
            .to_string();
        let mut stmt = conn
            .prepare_cached(
                "SELECT COALESCE(SUM(cost_usd), 0.0) FROM usage \
                 WHERE api_key_id = ?1 AND id != ?2 AND client_response = 1 \
                   AND (billing_source IS NULL OR billing_source != 'payg_overflow') \
                   AND created_at >= ?3",
            )
            .map_err(map_db_error)?;
        let spent: f64 = stmt
            .query_row(rusqlite::params![api_key_id, exclude_usage_id, week_start], |r| r.get(0))
            .map_err(map_db_error)?;
        if spent >= cap {
            return Ok(true);
        }
    }
    if let Some(cap) = five_hour_cap
        && anchor_live != 0
        && let Some(anchor_ts) = anchor
    {
        let mut stmt = conn
            .prepare_cached(
                "SELECT COALESCE(SUM(cost_usd), 0.0) FROM usage \
                 WHERE api_key_id = ?1 AND id != ?2 AND client_response = 1 \
                   AND (billing_source IS NULL OR billing_source != 'payg_overflow') \
                   AND created_at >= ?3",
            )
            .map_err(map_db_error)?;
        let spent: f64 = stmt
            .query_row(rusqlite::params![api_key_id, exclude_usage_id, anchor_ts], |r| r.get(0))
            .map_err(map_db_error)?;
        if spent >= cap {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(feature = "payments")]
pub(crate) fn debit_usage(conn: &Connection, usage_id: i64) -> Result<Option<i64>> {
    let row: Option<(i64, f64, Option<String>)> = {
        let mut stmt = conn
            .prepare_cached(
                "SELECT api_key_id, cost_usd, billing_source FROM usage \
                 WHERE id = ?1 AND client_response = 1 AND credits_debited = 0 \
                   AND api_key_id IS NOT NULL AND cost_usd > 0",
            )
            .map_err(map_db_error)?;
        stmt.query_row([usage_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .optional()
            .map_err(map_db_error)?
    };
    let Some((key, cost_usd, existing_source)) = row else {
        return Ok(None);
    };
    let cost = usd_to_micro_units_ceil(cost_usd);
    // Zero is a real answer ("nothing was charged"), not a missing one: a key
    // that is not credit-based and an exhausted balance both land here.
    let mut charged = 0i64;
    let mut resolved_source: Option<&'static str> = None;
    if crate::credits_ledger::is_credit_based(conn, key)? {
        let has_active_plan = crate::credits_ledger::has_active_plan_cycle(conn, key)?;
        let overflow_enabled = crate::credits_ledger::payg_overflow_enabled(conn, key)?;
        let forced_overflow = existing_source.as_deref() == Some("payg_overflow")
            || (has_active_plan
                && overflow_enabled
                && plan_quota_window_exhausted(conn, key, usage_id)?);
        let filter = if forced_overflow {
            crate::credits_ledger::SpendLotFilter::PaygOnly
        } else if has_active_plan && !overflow_enabled {
            crate::credits_ledger::SpendLotFilter::ExpiringOnly
        } else {
            crate::credits_ledger::SpendLotFilter::All
        };
        let split = crate::credits_ledger::record_spend_with_filter(conn, key, cost, filter)?;
        charged = split.total_units;
        if charged > 0 {
            resolved_source = Some(if forced_overflow {
                "payg_overflow"
            } else if !has_active_plan {
                "payg"
            } else if split.payg_units > 0 {
                "payg_overflow"
            } else {
                "plan"
            });
        }
        if charged < cost {
            tracing::warn!(
                api_key_id = key,
                cost_units = cost,
                charged_units = charged,
                "credit overrun: remaining balance exhausted; further prepaid requests denied"
            );
        }
    }
    let mut update_stmt = conn
        .prepare_cached(
            "UPDATE usage SET credits_debited = 1, charged_units = ?2, \
             billing_source = COALESCE(billing_source, ?3) WHERE id = ?1",
        )
        .map_err(map_db_error)?;
    update_stmt
        .execute(rusqlite::params![usage_id, charged, resolved_source])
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
