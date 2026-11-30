//! The paid Coding Plan is ONE pool whose windows are conjunctive.
//!
//! `api.z.ai/api/monitor/usage/quota/limit` answers with a `data.limits` array
//! holding several independent windows over the same subscription (session /
//! weekly / monthly). They are not alternatives: the plan is spent as soon as
//! *any* one of them runs out, so the pool's remaining budget is the minimum
//! across the array. Reducing the array with an `any`/`max` would advertise
//! headroom that the subscription does not have, and every request routed on
//! that headroom would be rejected upstream.
//!
//! All figures are reported on a percentage scale, which is the only unit the
//! two upstreams agree on: token counts reset per window and are not
//! comparable across them.

use super::dual::status_pool;
use super::envelope::{as_i64, envelope_is_success, normalize_epoch};
use openproxy_types::quota::{QuotaPool, QuotaPoolStatus, QuotaSource};
use openproxy_types::{CoreError, Result};
use serde_json::Value;

/// One rolling window of a paid subscription.
struct Window {
    /// Percent of the window still available, floored to `0..=100`.
    ///
    /// Flooring rather than rounding is deliberate: a rounded-up remaining
    /// percentage would let a nearly-spent window route one more request than
    /// the subscription authorizes.
    remaining_pct: i64,
    reset_at: Option<i64>,
}

/// The single reason published for every unreadable paid snapshot.
///
/// Fixed and upstream-free: a rejected body is attacker-influenced and may
/// echo the credential that carried the request, so no fragment of it is ever
/// interpolated. The absence of a per-window detail here is the point.
fn unreadable() -> CoreError {
    CoreError::Parse("Z.ai Coding Plan returned an unreadable quota".into())
}

/// Read an epoch sent in seconds or milliseconds, fail-closed.
///
/// A timestamp that is *present but unreadable* is an error rather than
/// `None`: an unreadable expiry is uncertainty about the validity window, and
/// uncertainty must not authorize inference.
fn epoch(value: &Value, key: &str) -> Result<Option<i64>> {
    let Some(raw) = value.get(key).filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    as_i64(Some(raw))
        .and_then(normalize_epoch)
        .map(Some)
        .ok_or_else(unreadable)
}

/// Remaining share of one window as an integer percent.
///
/// `percentage` is USED percent on the official 0..100 scale, including
/// values below one percent. It is never a remaining fraction. Counters, when
/// provided, are validated separately and can only lower the reported budget.
fn remaining_percent(limit: &Value) -> Option<i64> {
    let percent = match limit.get("percentage").filter(|v| !v.is_null()) {
        Some(value) => {
            let used = value
                .as_f64()
                .filter(|v| v.is_finite() && (0.0..=100.0).contains(v))?;
            Some(100.0 - used)
        }
        None => None,
    };
    let counters = match limit.get("number").filter(|v| !v.is_null()) {
        Some(value) => {
            let number = as_i64(Some(value)).filter(|v| *v > 0)?;
            let used = match limit
                .get("usage")
                .or_else(|| limit.get("used"))
                .or_else(|| limit.get("currentValue"))
            {
                Some(v) => Some(as_i64(Some(v)).filter(|v| *v >= 0)?),
                None => None,
            };
            let remaining = match limit.get("remaining").filter(|v| !v.is_null()) {
                Some(v) => Some(as_i64(Some(v)).filter(|v| *v >= 0 && *v <= number)?),
                None => None,
            };
            let derived = used.map(|v| number.saturating_sub(v).max(0));
            let budget = match (remaining, derived) {
                (Some(r), Some(d)) => r.min(d),
                (Some(r), None) | (None, Some(r)) => r,
                (None, None) => return None,
            };
            Some(budget as f64 * 100.0 / number as f64)
        }
        None => None,
    };
    let remaining = match (percent, counters) {
        (Some(p), Some(c)) => p.min(c),
        (Some(p), None) | (None, Some(p)) => p,
        (None, None) => return None,
    };
    Some(remaining.clamp(0.0, 100.0).floor() as i64)
}

fn parse_window(limit: &Value) -> Result<Window> {
    Ok(Window {
        remaining_pct: remaining_percent(limit).ok_or_else(unreadable)?,
        reset_at: epoch(limit, "nextResetTime")?,
    })
}

/// Every window of the subscription, or a failure.
///
/// An empty or absent array is an error, never an unlimited plan: the
/// subscription list already proved the account *has* a paid plan, so a
/// limits body we cannot read is missing information, and inventing a full
/// budget to fill the gap would route traffic the subscription never
/// authorized.
fn windows(data: &Value) -> Result<Vec<Window>> {
    let limits = data
        .get("limits")
        .and_then(Value::as_array)
        .ok_or_else(unreadable)?;
    if limits.is_empty() {
        return Err(unreadable());
    }
    limits.iter().map(parse_window).collect()
}

/// The subscription the account is actually paying for, if any.
///
/// * `Ok(None)` — the list was read successfully and holds no `VALID`,
///   in-period entry. That is an affirmative statement that no plan is
///   active, which is the only thing that may be published as
///   [`QuotaPoolStatus::Absent`].
/// * `Err(_)` — the list itself is malformed. Absence must be *confirmed*,
///   never assumed from a body we could not read.
fn active_subscription(subscription: &Value) -> Result<Option<&Value>> {
    let data = subscription
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(unreadable)?;
    let mut active = None;
    for entry in data {
        let status = entry
            .get("status")
            .and_then(Value::as_str)
            .ok_or_else(unreadable)?;
        if ![
            "VALID",
            "EXPIRED",
            "INVALID",
            "CANCELLED",
            "CANCELED",
            "INACTIVE",
        ]
        .iter()
        .any(|s| status.eq_ignore_ascii_case(s))
        {
            return Err(unreadable());
        }
        let in_period = match entry.get("inCurrentPeriod") {
            Some(v) => v.as_bool().ok_or_else(unreadable)?,
            None => true,
        };
        if status.eq_ignore_ascii_case("VALID") && in_period && active.is_none() {
            active = Some(entry);
        }
    }
    Ok(active)
}

/// Build the pool from an active subscription and its readable limits body.
///
/// Plan name and per-model detail are delegated to the legacy parser so both
/// quota paths name and decompose a Coding Plan identically; only the
/// aggregation across windows is new here.
fn plan_pool(subscription: &Value, limits: &Value, now: u64) -> Result<QuotaPool> {
    let data = limits
        .get("data")
        .filter(|d| d.is_object())
        .ok_or_else(unreadable)?;
    let windows = windows(data)?;

    // Conjunctive: the tightest window governs the whole pool.
    let binding = windows
        .iter()
        .min_by_key(|w| w.remaining_pct)
        .ok_or_else(unreadable)?;
    let remaining = binding.remaining_pct;
    let reset_at = binding
        .reset_at
        .or_else(|| windows.iter().filter_map(|w| w.reset_at).min());

    let expires_at = epoch(
        active_subscription(subscription)?.ok_or_else(unreadable)?,
        "periodEndTime",
    )?;
    let status = match expires_at {
        Some(expires) if expires as u64 <= now => QuotaPoolStatus::Expired,
        _ if remaining <= 0 => QuotaPoolStatus::Exhausted,
        _ => QuotaPoolStatus::Active,
    };

    let legacy = super::parse_zai_coding_plan_quota(Some(subscription), Some(limits))
        .ok_or_else(unreadable)?;

    Ok(QuotaPool {
        id: "coding-plan".into(),
        source: QuotaSource::CodingPlan,
        plan_name: legacy.plan_name,
        status,
        unit: "percentage".into(),
        used: Some(100 - remaining),
        limit: Some(100),
        remaining: Some(remaining),
        reset_at: reset_at.map(|v| v.to_string()),
        expires_at: expires_at.map(|v| v.to_string()),
        starts_at: None,
        // Empty means the whole catalog, which is exactly the Coding Plan's
        // contract: it is an account-wide entitlement, not a per-model grant.
        model_ids: Vec::new(),
        model_details: legacy.model_details,
        fetch_error: None,
        last_fetched_at: now.to_string(),
    })
}

/// Pools published for the paid Coding Plan source.
///
/// Exactly one pool, always: the plan is account-wide, so there is nothing to
/// partition by. A failed envelope or unreadable window set is an error the
/// caller turns into [`QuotaPoolStatus::Unavailable`]; only a successfully
/// read subscription list with nothing active in it is [`QuotaPoolStatus::Absent`].
pub(crate) fn parse_coding_plan_pools(
    subscription: &Value,
    limits: &Value,
    now: u64,
) -> Result<Vec<QuotaPool>> {
    if !envelope_is_success(subscription) {
        return Err(unreadable());
    }
    if active_subscription(subscription)?.is_none() {
        // Confirmed absence outranks the limits read: with no plan to meter,
        // the limits endpoint legitimately answers "no coding plan" with a
        // failed envelope, and that must not read as an unreadable snapshot.
        return Ok(vec![status_pool(
            QuotaSource::CodingPlan,
            QuotaPoolStatus::Absent,
            None,
            now,
        )]);
    }
    if !envelope_is_success(limits) {
        return Err(unreadable());
    }
    Ok(vec![plan_pool(subscription, limits, now)?])
}

#[cfg(test)]
#[path = "../../../../tests/unit/adapters__zai__quota__coding_plan.rs"]
mod tests;
