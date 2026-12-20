//! Settings and column update operations for combos and targets.

use openproxy_types::combos::{ComboTimeoutOverrides, PriorityMode};
use openproxy_types::config::CooldownMode;
use openproxy_types::error::{CoreError, Result};
use openproxy_types::ids::{ComboId, ComboTargetId};
use openproxy_types::pricing_schedule::PricingSchedule;
use rusqlite::{Connection, params};

define_column_updaters! {
    table: "combo_targets",
    id_type: ComboTargetId,
    id_field: |id| id.0,
    pub fn update_target_priority(new_order: i32 => new_order as i64) => "priority_order";
    pub(crate) fn raw_update_target_weight(weight: i64) => "weight";
    pub fn update_target_active(active: bool => i64::from(active)) => "active";
    pub fn update_target_reserve(reserve: bool => i64::from(reserve)) => "reserve";
    pub(crate) fn raw_update_target_cooldown_mode(mode: Option<&str>) => "cooldown_mode";
    pub(crate) fn raw_update_target_thinking_effort(effort: Option<&str>) => "thinking_effort";
    pub fn update_target_cooldown_base(base: Option<u64> => base.map(|v| v as i64)) => "cooldown_base_secs";
    pub fn update_target_cooldown_max(max: Option<u64> => max.map(|v| v as i64)) => "cooldown_max_secs";
    pub fn update_target_cooldown_factor(factor: Option<u32> => factor.map(i64::from)) => "cooldown_factor";
    pub fn update_target_description(description: Option<&str>) => "description";
    pub fn update_target_selected_accounts(accounts: Option<&str>) => "selected_accounts";
    pub fn update_target_client_profile(client_profile: Option<&str>) => "client_profile";
}

define_column_updaters! {
    table: "combos",
    id_type: ComboId,
    id_field: |id| id.0,
    not_found: |id| CoreError::ComboNotFound(id.0),
    pub fn update_context_window(context_window: Option<i64>) => "context_window";
    pub fn update_max_output_tokens(max_output_tokens: Option<i64>) => "max_output_tokens";
    pub(crate) fn raw_update_combo_priority_mode(mode: Option<&str>) => "priority_mode";
    pub(crate) fn raw_update_combo_cooldown_mode(mode: Option<&str>) => "cooldown_mode";
    pub fn update_cooldown_base(base: Option<u64> => base.map(|v| v as i64)) => "cooldown_base_secs";
    pub fn update_cooldown_max(max: Option<u64> => max.map(|v| v as i64)) => "cooldown_max_secs";
    pub fn update_cooldown_factor(factor: Option<u32> => factor.map(i64::from)) => "cooldown_factor";
    pub fn update_preventive_rate_limit(enabled: bool => i64::from(enabled)) => "preventive_rate_limit";
    pub(crate) fn raw_update_combo_lkgp_rate(rate: Option<f64>) => "lkgp_exploration_rate";
    pub(crate) fn raw_update_combo_selection_window(window: Option<i64>) => "selection_window_secs";
    pub fn update_decision_model(model: Option<&str>) => "decision_model";
    pub fn update_decision_timeout(timeout_ms: Option<u64> => timeout_ms.map(|v| v as i64)) => "decision_timeout_ms";
    pub fn update_modality_gate(gate: Option<bool> => gate.map(i64::from)) => "modality_gate";
    pub fn update_sanitize_response(enabled: Option<bool> => enabled.map(i64::from)) => "sanitize_response";
    pub fn update_real_model_id(model_id: Option<&str>) => "real_model_id";
    pub fn update_purge_reasoning(purge: Option<bool> => purge.map(i64::from)) => "purge_reasoning";
    pub(crate) fn raw_update_combo_pricing_schedule(schedule: Option<&str>) => "pricing_schedule";
    pub(crate) fn raw_update_combo_timeout_overrides(overrides: Option<&str>) => "timeout_overrides";
}

/// Set the combo's own list price. Input and output are all-or-nothing: both
/// rates present (or both cleared), because a half-priced combo would silently
/// fall back to the target model on one side of the bill. The cached-input rate
/// is optional but only allowed while that pair exists, so a cached rate can
/// never outlive the base price it discounts. Rates are USD per 1M tokens and
/// must be finite and non-negative.
pub fn update_combo_pricing(
    conn: &Connection,
    id: ComboId,
    input_per_1m: Option<f64>,
    output_per_1m: Option<f64>,
    cached_per_1m: Option<f64>,
) -> Result<()> {
    if input_per_1m.is_some() != output_per_1m.is_some() {
        return Err(CoreError::Validation(
            "combo pricing needs both pricing_input_per_1m and pricing_output_per_1m (or neither)"
                .into(),
        ));
    }
    if input_per_1m.is_none() && cached_per_1m.is_some() {
        return Err(CoreError::Validation(
            "combo pricing_cached_per_1m needs the input/output price pair".into(),
        ));
    }
    for rate in [input_per_1m, output_per_1m, cached_per_1m]
        .into_iter()
        .flatten()
    {
        if !rate.is_finite() || rate < 0.0 {
            return Err(CoreError::Validation(format!(
                "combo price must be a finite, non-negative USD rate per 1M tokens, got {rate}"
            )));
        }
    }
    crate::crud::execute_check_affected(
        conn,
        "UPDATE combos SET pricing_input_per_1m = ?1, pricing_output_per_1m = ?2, pricing_cached_per_1m = ?3 WHERE id = ?4",
        rusqlite::params![input_per_1m, output_per_1m, cached_per_1m, id.0],
        "failed to update combo pricing",
        || CoreError::ComboNotFound(id.0),
    )
}

/// Replace (or clear, with `None`) the combo's time-of-day price schedule.
///
/// The schedule is validated with [`PricingSchedule::validate`] before anything
/// is written, so an unbillable tariff (non-UTC timezone, negative rate, empty
/// or overlapping windows) never reaches the database and never silently turns
/// a priced combo into an unpriced one. The flat `pricing_*` columns are left
/// alone: a schedule *wins* over them at billing time, and clearing the
/// schedule must reveal the previous flat price again.
pub fn update_combo_pricing_schedule(
    conn: &Connection,
    id: ComboId,
    schedule: Option<&PricingSchedule>,
) -> Result<()> {
    let Some(schedule) = schedule else {
        return raw_update_combo_pricing_schedule(conn, id, None);
    };
    schedule.validate()?;
    let json = serde_json::to_string(schedule).map_err(|e| {
        CoreError::Validation(format!("pricing_schedule could not be serialized: {e}"))
    })?;
    raw_update_combo_pricing_schedule(conn, id, Some(&json))
}

/// Replace (or clear, with `None`) the combo's phased timeout overrides.
///
/// Every configured phase is validated (`1..=3_600_000` ms) before anything is
/// written, so an invalid deadline never reaches the database and never turns
/// an inherited budget into a half-applied one. An empty object means "inherit
/// every phase", exactly like `None`, and is normalized to SQL `NULL` instead
/// of storing `{}`.
pub fn update_combo_timeout_overrides(
    conn: &Connection,
    id: ComboId,
    overrides: Option<&ComboTimeoutOverrides>,
) -> Result<()> {
    let Some(overrides) = overrides
        .copied()
        .and_then(ComboTimeoutOverrides::normalized)
    else {
        return raw_update_combo_timeout_overrides(conn, id, None);
    };
    overrides.validate()?;
    let json = serde_json::to_string(&overrides).map_err(|e| {
        CoreError::Validation(format!("timeout_overrides could not be serialized: {e}"))
    })?;
    raw_update_combo_timeout_overrides(conn, id, Some(&json))
}

pub fn update_target_weight(
    conn: &Connection,
    target_id: ComboTargetId,
    weight: i32,
) -> Result<()> {
    if weight <= 0 {
        return Err(CoreError::Validation(format!(
            "combo_target weight must be positive, got {weight}"
        )));
    }
    raw_update_target_weight(conn, target_id, weight as i64)
}

pub fn update_target_cooldown_mode(
    conn: &Connection,
    target_id: ComboTargetId,
    mode: Option<&str>,
) -> Result<()> {
    let mode_str = match mode {
        None => None,
        Some(s) => Some(
            CooldownMode::parse(s)
                .map_err(CoreError::Validation)?
                .as_str(),
        ),
    };
    raw_update_target_cooldown_mode(conn, target_id, mode_str)
}

pub fn update_target_thinking_effort(
    conn: &Connection,
    target_id: ComboTargetId,
    effort: Option<&str>,
) -> Result<()> {
    let effort_str = match effort {
        Some(s) if !s.trim().is_empty() && s != "passthrough" => Some(s.trim()),
        _ => None,
    };
    raw_update_target_thinking_effort(conn, target_id, effort_str)
}

pub fn update_priority_mode(conn: &Connection, id: ComboId, mode: Option<&str>) -> Result<()> {
    let value: Option<&str> = match mode {
        None => None,
        Some(s) => {
            let parsed = PriorityMode::parse(s).map_err(CoreError::Validation)?;
            Some(parsed.as_str())
        }
    };
    raw_update_combo_priority_mode(conn, id, value)
}

pub fn update_cooldown_settings(
    conn: &Connection,
    id: ComboId,
    mode: Option<&str>,
    base: Option<u64>,
    max: Option<u64>,
    factor: Option<u32>,
) -> Result<()> {
    let mode_value: Option<&str> = match mode {
        None => None,
        Some(s) => {
            let parsed = CooldownMode::parse(s).map_err(CoreError::Validation)?;
            Some(parsed.as_str())
        }
    };
    crate::crud::execute_check_affected(
        conn,
        "UPDATE combos SET cooldown_mode = ?1, \
                            cooldown_base_secs = ?2, \
                            cooldown_max_secs = ?3, \
                            cooldown_factor = ?4 \
         WHERE id = ?5",
        params![
            mode_value,
            base.map(|v| v as i64),
            max.map(|v| v as i64),
            factor.map(i64::from),
            id.0
        ],
        format!("update cooldown settings for combo {}", id.0),
        || CoreError::ComboNotFound(id.0),
    )
}

pub fn update_cooldown_mode(conn: &Connection, id: ComboId, mode: Option<&str>) -> Result<()> {
    let mode_value: Option<&str> = match mode {
        None => None,
        Some(s) => {
            let parsed = CooldownMode::parse(s).map_err(CoreError::Validation)?;
            Some(parsed.as_str())
        }
    };
    raw_update_combo_cooldown_mode(conn, id, mode_value)
}

pub fn update_lkgp_settings(
    conn: &Connection,
    id: ComboId,
    exploration_rate: Option<f64>,
) -> Result<()> {
    if let Some(rate) = exploration_rate
        && !(0.0..=1.0).contains(&rate)
    {
        return Err(CoreError::Validation(format!(
            "lkgp_exploration_rate must be in [0.0, 1.0], got {rate}"
        )));
    }
    raw_update_combo_lkgp_rate(conn, id, exploration_rate)
}

pub fn update_selection_window(
    conn: &Connection,
    id: ComboId,
    window_secs: Option<u64>,
) -> Result<()> {
    raw_update_combo_selection_window(conn, id, window_secs.map(|v| v as i64))
}

/// Set or clear (`0.0`) the combo's percentage discount over its official list
/// price (flat `pricing_*` trio or resolved `pricing_schedule` band).
///
/// # Errors
/// Returns [`CoreError::Validation`] if `discount_pct` is not finite or outside
/// `[0.0, 100.0)`, [`CoreError::NotFound`] if the combo does not exist, or
/// propagates DB failures.
pub fn update_combo_pricing_discount(
    conn: &Connection,
    id: ComboId,
    discount_pct: f64,
) -> Result<()> {
    let normalized = openproxy_types::validate_pricing_discount_pct(discount_pct)?;
    let changed = conn
        .execute(
            "UPDATE combos SET pricing_discount_pct = ?1 WHERE id = ?2",
            params![normalized, id.0],
        )
        .map_err(crate::error::map_db_error_ctx("update combo pricing_discount_pct"))?;
    if changed == 0 {
        return Err(CoreError::NotFound {
            what: "combo".into(),
            id: id.0.to_string(),
        });
    }
    crate::conn::bump_routing_config_epoch();
    Ok(())
}
