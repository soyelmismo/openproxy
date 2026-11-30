//! Credit tiers: reusable key-shaping presets referenced by packages.
//!
//! A tier bundles what a buyer's key is *allowed to reach* (model/provider/
//! combo allowlists) plus the quota caps that bound the spend. Packages point
//! at a tier, so editing the tier reshapes every key sold through it without
//! touching the packages one by one.
//!
//! Money invariant: when a tier carries an allowlist, the key is forced into
//! `only_whitelisted = 1`. Leveraged credit must never reach a model outside
//! the tier — an allowlist that is not enforced is a suggestion, not a gate.

use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};

/// Key-shaping payload of a tier. `None` allowlist = leave the key as-is.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TierConfig {
    pub weekly_usd_cap: Option<f64>,
    pub five_hour_usd_cap: Option<f64>,
    pub allowed_models: Option<Vec<String>>,
    pub allowed_providers: Option<Vec<String>>,
    pub allowed_combos: Option<Vec<String>>,
    pub only_whitelisted: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CreditTier {
    pub id: i64,
    pub name: String,
    pub config: TierConfig,
    pub active: bool,
    /// Plan commerce (the tier IS the product since 000115): what the buyer
    /// pays. `None` = draft, not listed for sale.
    pub price_usd: Option<f64>,
    /// Balance credited on payment. `None` = 1:1 (credit == price).
    pub credit_usd: Option<f64>,
    /// Plan lifetime in days; the balance lot expires after this many days.
    /// The key itself keeps living (re-subscription is the buyer's choice).
    pub ttl_days: i64,
    /// How many live keys inherited this tier (the single-source-of-truth
    /// propagation surface: an edit re-shapes exactly this many keys).
    pub key_count: i64,
    /// Max seats sold of this plan (000130). 0 = unlimited. A seat is taken
    /// by a live customer key; a pending anonymous mint order reserves one.
    pub stock: i64,
}

impl CreditTier {
    /// Listed for sale: active and with a price the buyer would pay.
    pub fn sellable(&self) -> bool {
        self.active && self.price_usd.is_some()
    }
}

const TIER_COLS: &str = "t.id, t.name, t.models_json, t.providers_json, t.combos_json, \
                         t.only_whitelisted, t.weekly_usd_cap, \
                         t.five_hour_usd_cap, t.active, t.price_usd, t.credit_usd, t.ttl_days, t.stock";

fn json_vec(raw: Option<String>) -> Option<Vec<String>> {
    raw.and_then(|j| serde_json::from_str(&j).ok())
}

fn row_to_tier(row: &rusqlite::Row<'_>) -> rusqlite::Result<CreditTier> {
    Ok(CreditTier {
        id: row.get(0)?,
        name: row.get(1)?,
        config: TierConfig {
            allowed_models: json_vec(row.get(2)?),
            allowed_providers: json_vec(row.get(3)?),
            allowed_combos: json_vec(row.get(4)?),
            only_whitelisted: row.get::<_, Option<i64>>(5)?.map(|v| v != 0),
            weekly_usd_cap: row.get(6)?,
            five_hour_usd_cap: row.get(7)?,
        },
        active: row.get::<_, i64>(8)? != 0,
        price_usd: row.get(9)?,
        credit_usd: row.get(10)?,
        ttl_days: row.get::<_, Option<i64>>(11)?.unwrap_or(30),
        stock: row.get(12).unwrap_or(0),
        key_count: row.get(13).unwrap_or(0),
    })
}

/// Every tier, with the number of live keys inheriting it.
///
/// # Errors
/// Propagates DB failures.
pub fn list(conn: &Connection) -> openproxy_types::Result<Vec<CreditTier>> {
    let mut stmt = conn
        .prepare(&format!(
            "SELECT {TIER_COLS}, \
             (SELECT COUNT(*) FROM api_keys k WHERE k.tier_id = t.id) \
             FROM credit_tiers t ORDER BY t.active DESC, t.name ASC"
        ))
        .map_err(openproxy_db::error::map_db_error)?;
    let rows = stmt
        .query_map([], row_to_tier)
        .map_err(openproxy_db::error::map_db_error)?;
    rows.collect::<Result<Vec<_>, _>>()
        .map_err(openproxy_db::error::map_db_error)
}

/// Fetch one tier.
///
/// # Errors
/// Propagates DB failures.
pub fn get(conn: &Connection, id: i64) -> openproxy_types::Result<Option<CreditTier>> {
    conn.query_row(
        &format!(
            "SELECT {TIER_COLS}, \
             (SELECT COUNT(*) FROM api_keys k WHERE k.tier_id = t.id) \
             FROM credit_tiers t WHERE t.id = ?1"
        ),
        params![id],
        row_to_tier,
    )
    .optional()
    .map_err(openproxy_db::error::map_db_error)
}

mod seats;
pub use seats::{seats_left, seats_taken};

fn validate_name(name: &str) -> openproxy_types::Result<String> {
    let name = name.trim().to_string();
    if name.is_empty() || name.len() > 64 {
        return Err(openproxy_types::CoreError::Validation(
            "tier name must be 1..=64 characters".into(),
        ));
    }
    Ok(name)
}

/// Plan commerce sanity (000115): a listed price and credit must be positive,
/// the lifetime must be at least one day. `None` price = draft, `None` credit
/// = 1:1.
fn validate_plan(
    price_usd: Option<f64>,
    credit_usd: Option<f64>,
    ttl_days: Option<i64>,
) -> openproxy_types::Result<(Option<f64>, Option<f64>, i64)> {
    if let Some(p) = price_usd
        && crate::credits::usd_to_units(p)
            .and_then(|units| units.checked_add(9_999))
            .is_none()
    {
        return Err(openproxy_types::CoreError::Validation(
            "price_usd must be a positive number".into(),
        ));
    }
    if let Some(c) = credit_usd
        && crate::credits::usd_to_units(c).is_none()
    {
        return Err(openproxy_types::CoreError::Validation(
            "credit_usd must be a positive number".into(),
        ));
    }
    let ttl = ttl_days.unwrap_or(30);
    if !(1..=36_500).contains(&ttl) {
        return Err(openproxy_types::CoreError::Validation(
            "ttl_days must be between 1 and 36500".into(),
        ));
    }
    Ok((price_usd, credit_usd, ttl))
}

/// Seat cap: 0 = unlimited, positive = max seats sold. Negative is a typo,
/// not a cap.
///
/// # Errors
/// Rejects negative caps.
fn validate_stock(stock: Option<i64>) -> openproxy_types::Result<i64> {
    match stock {
        None => Ok(0),
        Some(s) if s >= 0 => Ok(s),
        Some(s) => Err(openproxy_types::CoreError::Validation(format!(
            "stock must be 0 (unlimited) or a positive seat count, got {s}"
        ))),
    }
}

fn sanitize(config: &TierConfig) -> TierConfig {
    fn cap(v: Option<f64>) -> Option<f64> {
        match v {
            Some(x) if x.is_finite() && x >= 0.0 => Some(x),
            _ => None,
        }
    }
    TierConfig {
        weekly_usd_cap: cap(config.weekly_usd_cap),
        five_hour_usd_cap: cap(config.five_hour_usd_cap),
        allowed_models: config.allowed_models.clone(),
        allowed_providers: config.allowed_providers.clone(),
        allowed_combos: config.allowed_combos.clone(),
        only_whitelisted: config.only_whitelisted,
    }
}

/// The commerce half of a tier (000115): the plan the buyer sees.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct PlanCommerce {
    pub price_usd: Option<f64>,
    pub credit_usd: Option<f64>,
    pub ttl_days: i64,
    /// Seat cap (000130). `None` = keep unlimited (0). Negative is invalid.
    #[serde(default)]
    pub stock: Option<i64>,
}

/// Create a tier. Duplicate names are rejected by the UNIQUE index.
///
/// # Errors
/// Validation and DB failures.
pub fn create(
    conn: &Connection,
    name: &str,
    config: &TierConfig,
    plan: &PlanCommerce,
) -> openproxy_types::Result<CreditTier> {
    let name = validate_name(name)?;
    let cfg = sanitize(config);
    // The admin UI sends ONE merged selection; combo entries (`combo:` prefix
    // or names matching a live combo row) must land in combos_json or the
    // routing gate never matches them. Store a canonical row.
    let (models, combos) = partition_names(
        conn,
        cfg.allowed_models.as_ref(),
        cfg.allowed_combos.as_ref(),
    )?;
    let (price_usd, credit_usd, ttl_days) =
        validate_plan(plan.price_usd, plan.credit_usd, Some(plan.ttl_days))?;
    let stock = validate_stock(plan.stock)?;
    conn.execute(
        "INSERT INTO credit_tiers (name, models_json, providers_json, combos_json, \
             only_whitelisted, weekly_usd_cap, five_hour_usd_cap, \
             price_usd, credit_usd, ttl_days, stock) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            name,
            models
                .as_ref()
                .map(|v| serde_json::to_string(v).unwrap_or_default()),
            cfg.allowed_providers
                .as_ref()
                .map(|v| serde_json::to_string(v).unwrap_or_default()),
            combos
                .as_ref()
                .map(|v| serde_json::to_string(v).unwrap_or_default()),
            cfg.only_whitelisted.map(i64::from),
            cfg.weekly_usd_cap,
            cfg.five_hour_usd_cap,
            price_usd,
            credit_usd,
            ttl_days,
            stock,
        ],
    )
    .map_err(openproxy_db::error::map_db_error)?;
    let id = conn.last_insert_rowid();
    get(conn, id)?
        .ok_or_else(|| openproxy_types::CoreError::Internal("tier vanished after insert".into()))
}

/// Update a tier. `config: Some` replaces the whole payload (the admin UI
/// always sends the complete object); package references stay intact.
///
/// # Errors
/// Validation and DB failures.
pub fn update(
    conn: &Connection,
    id: i64,
    name: Option<&str>,
    config: Option<&TierConfig>,
    active: Option<bool>,
    plan: Option<&PlanCommerce>,
) -> openproxy_types::Result<()> {
    super::transaction(conn, |conn| {
        update_tier(conn, id, name, config, active, plan)
    })
}

fn update_tier(
    conn: &Connection,
    id: i64,
    name: Option<&str>,
    config: Option<&TierConfig>,
    active: Option<bool>,
    plan: Option<&PlanCommerce>,
) -> openproxy_types::Result<()> {
    if let Some(n) = name {
        let name = validate_name(n)?;
        conn.execute(
            "UPDATE credit_tiers SET name = ?1, updated_at = datetime('now') WHERE id = ?2",
            params![name, id],
        )
        .map_err(openproxy_db::error::map_db_error)?;
    }
    if let Some(c) = config {
        let cfg = sanitize(c);
        // Same canonical partition as create: combo names into combos_json,
        // model ids into models_json (see the create path for the why).
        let (models, combos) = partition_names(
            conn,
            cfg.allowed_models.as_ref(),
            cfg.allowed_combos.as_ref(),
        )?;
        conn.execute(
            "UPDATE credit_tiers SET models_json = ?1, providers_json = ?2, combos_json = ?3, \
                 only_whitelisted = ?4, weekly_usd_cap = ?5, \
                 five_hour_usd_cap = ?6, updated_at = datetime('now') WHERE id = ?7",
            params![
                models
                    .as_ref()
                    .map(|v| serde_json::to_string(v).unwrap_or_default()),
                cfg.allowed_providers
                    .as_ref()
                    .map(|v| serde_json::to_string(v).unwrap_or_default()),
                combos
                    .as_ref()
                    .map(|v| serde_json::to_string(v).unwrap_or_default()),
                cfg.only_whitelisted.map(i64::from),
                cfg.weekly_usd_cap,
                cfg.five_hour_usd_cap,
                id,
            ],
        )
        .map_err(openproxy_db::error::map_db_error)?;
    }
    if let Some(a) = active {
        conn.execute(
            "UPDATE credit_tiers SET active = ?1, updated_at = datetime('now') WHERE id = ?2",
            params![i64::from(a), id],
        )
        .map_err(openproxy_db::error::map_db_error)?;
    }
    // The plan half (price/credit/ttl/stock) updates separately from the
    // access contract: a sale-off toggle (active) must not need the whole
    // payload. `stock: None` PRESERVES the stored seat cap; `Some` replaces
    // it (0 = unlimited) — an edit of the price must never wipe the seats.
    if let Some(p) = plan {
        let (price, credit, ttl) = validate_plan(p.price_usd, p.credit_usd, Some(p.ttl_days))?;
        conn.execute(
            "UPDATE credit_tiers SET price_usd = ?1, credit_usd = ?2, ttl_days = ?3, \
                 updated_at = datetime('now') WHERE id = ?4",
            params![price, credit, ttl, id],
        )
        .map_err(openproxy_db::error::map_db_error)?;
        if let Some(s) = p.stock {
            let stock = validate_stock(Some(s))?;
            conn.execute(
                "UPDATE credit_tiers SET stock = ?1, updated_at = datetime('now') WHERE id = ?2",
                params![stock, id],
            )
            .map_err(openproxy_db::error::map_db_error)?;
        }
    }
    // Single source of truth: a config edit re-shapes every key linked to
    // this tier, in the same transaction (Miguel, 2026-11-12). Active
    // toggles only affect NEW purchases, not already-linked keys.
    if config.is_some() {
        let keys = propagate_tier_to_keys(conn, id)?;
        if keys > 0 {
            tracing::info!(tier_id = id, keys, "tier propagated to linked keys");
        }
    }
    Ok(())
}

/// Delete a tier by id (no-op when it does not exist). Keys inherit their
/// contract from the tier at apply time, so a tier still linked to live keys
/// is refused by the caller (deleting one would orphan them).
///
/// # Errors
/// - [`openproxy_types::CoreError::Validation`] when keys still use it.
/// - Propagates DB failures.
pub fn delete(conn: &Connection, id: i64) -> openproxy_types::Result<()> {
    super::transaction(conn, |conn| delete_tier(conn, id))
}

fn delete_tier(conn: &Connection, id: i64) -> openproxy_types::Result<()> {
    if crate::credits::tiers::get(conn, id)?.is_none() {
        return Ok(());
    }
    let used: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM api_keys WHERE tier_id = ?1",
            params![id],
            |r| r.get(0),
        )
        .map_err(openproxy_db::error::map_db_error)?;
    let pending: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM credit_orders WHERE tier_id = ?1 \
         AND status IN ('pending', 'expired') AND datetime(expires_at, '+600 seconds') >= datetime('now'))",
        [id], |row| row.get(0),
    ).map_err(openproxy_db::error::map_db_error)?;
    if used > 0 || pending {
        return Err(openproxy_types::CoreError::Validation(format!(
            "tier is used by {used} key(s): deactivate it instead"
        )));
    }
    conn.execute("DELETE FROM credit_tiers WHERE id = ?1", params![id])
        .map_err(openproxy_db::error::map_db_error)?;
    Ok(())
}

mod shaping;
pub(crate) use shaping::partition_names;
#[cfg(test)]
pub(crate) use shaping::resolve_combo_ids;
pub use shaping::{
    apply_to_key, apply_to_key_forced, propagate_tier_to_keys, set_key_tier, tier_own_config,
};

pub use super::plan_grants::grant_plan;
