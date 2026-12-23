//! Combo administration service layer.

use crate::error::{CoreError, Result};
use crate::ids::{AccountId, ComboId, ComboTargetId, ModelRowId, ProviderId};
use openproxy_db::combos;
use rusqlite::Connection;
use serde::{Deserialize, Serialize};

/// Inputs for [`create_combo`].
///
/// The priority/cooldown/LKGP/selection-window fields are optional (migration
/// 000035). `None` means `Strict` priority, `Flat` cooldown and the global
/// `[cooldown]` numbers. A supplied `priority_mode` / `cooldown_mode` goes
/// through `combos::PriorityMode::parse` / `combos::CooldownMode::parse`, and an
/// unknown value surfaces as [`CoreError::Validation`] (HTTP 400).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateComboInput {
    pub name: String,
    pub strategy: String,
    pub race_size: Option<u8>,
    /// Priority mode for `Strategy::Priority`. `None` = `strict`. Ignored for
    /// `RoundRobin` / `Shuffle`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority_mode: Option<String>,
    /// Cooldown growth mode. `None` = `flat`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_mode: Option<String>,
    /// Per-combo cooldown base (seconds). `None` = global `[cooldown]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_base_secs: Option<u64>,
    /// Per-combo cooldown cap (seconds). `None` = global `[cooldown] max_secs`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_max_secs: Option<u64>,
    /// Per-combo exponential growth factor. `None` = global `[cooldown] factor`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_factor: Option<u32>,
    /// LKGP exploration rate (0.0–1.0). `None` = default 0.1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lkgp_exploration_rate: Option<f64>,
    /// Selection window (seconds) for `least_used` / `p2c`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection_window_secs: Option<u64>,
    /// Decision routing model for `priority_mode = "decision"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_model: Option<String>,
    /// Decision routing timeout in milliseconds. Default: 100ms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_timeout_ms: Option<u64>,
    /// Per-combo list price in USD per 1M input tokens. Both price fields must
    /// be set together; they win over the target model's price for every
    /// request routed through this combo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing_input_per_1m: Option<f64>,
    /// Per-combo list price in USD per 1M output tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing_output_per_1m: Option<f64>,
    /// Per-combo list price in USD per 1M cached input tokens, in the same
    /// dollar unit as the other two rates. Optional: when absent, cache reads
    /// bill at the input rate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing_cached_per_1m: Option<f64>,
    /// Time-of-day tariff. When present it wins over the flat `pricing_*` trio
    /// — even when those are unset — and each request bills the band covering
    /// its billing instant. Absent means "flat price only".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing_schedule: Option<openproxy_types::pricing_schedule::PricingSchedule>,
    /// Percentage discount `[0.0, 100.0)` applied to this combo's official list
    /// price (flat rates or resolved `pricing_schedule` band). Default `0.0`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing_discount_pct: Option<f64>,
    /// Per-combo phased timeout overrides, in milliseconds. Each configured
    /// phase replaces the inherited global/model deadline for every request
    /// routed through this combo; absent or `{}` inherits every phase.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_overrides: Option<openproxy_types::combos::ComboTimeoutOverrides>,
}

impl CreateComboInput {
    fn has_cooldown_settings(&self) -> bool {
        self.cooldown_mode.is_some()
            || self.cooldown_base_secs.is_some()
            || self.cooldown_max_secs.is_some()
            || self.cooldown_factor.is_some()
    }
}

/// Add a target to a combo: the historical flat-target wire shape plus
/// `sub_combo_id` for combo-in-combo targets. Exactly one of `model_row_id` /
/// `sub_combo_id` must be `Some`; [`combos::add_target`] enforces the XOR because
/// SQLite cannot add a CHECK constraint to a populated table.
///
/// `provider_id` is ignored for sub-combo targets: the stored row references the
/// virtual `"combo"` provider and routing goes through the sub-combo's children.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddTargetInput {
    pub provider_id: String,
    pub account_id: Option<AccountId>,
    pub model_row_id: Option<ModelRowId>,
    pub sub_combo_id: Option<ComboId>,
    pub priority_order: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_accounts: Option<Vec<AccountId>>,
    #[serde(default)]
    pub reserve: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_profile: Option<openproxy_types::ClientProfile>,
}

fn apply_combo_overrides(
    conn: &Connection,
    combo_id: ComboId,
    input: &CreateComboInput,
) -> Result<()> {
    if input.priority_mode.is_some() {
        combos::update_priority_mode(conn, combo_id, input.priority_mode.as_deref())?;
    }
    if input.has_cooldown_settings() {
        combos::update_cooldown_settings(
            conn,
            combo_id,
            input.cooldown_mode.as_deref(),
            input.cooldown_base_secs,
            input.cooldown_max_secs,
            input.cooldown_factor,
        )?;
    }
    if input.lkgp_exploration_rate.is_some() {
        combos::update_lkgp_settings(conn, combo_id, input.lkgp_exploration_rate)?;
    }
    if input.selection_window_secs.is_some() {
        combos::update_selection_window(conn, combo_id, input.selection_window_secs)?;
    }
    if input.decision_model.is_some() {
        combos::update_decision_model(conn, combo_id, input.decision_model.as_deref())?;
    }
    if input.decision_timeout_ms.is_some() {
        combos::update_decision_timeout(conn, combo_id, input.decision_timeout_ms)?;
    }
    if input.pricing_input_per_1m.is_some()
        || input.pricing_output_per_1m.is_some()
        || input.pricing_cached_per_1m.is_some()
    {
        // Input/output rates or neither: the validator rejects a half-set price
        // instead of quietly billing one side at zero, and rejects a cached
        // rate with no base pair to discount.
        combos::update_combo_pricing(
            conn,
            combo_id,
            input.pricing_input_per_1m,
            input.pricing_output_per_1m,
            input.pricing_cached_per_1m,
        )?;
    }
    if let Some(schedule) = input.pricing_schedule.as_ref() {
        // Validated already by `create_combo`; written here so a create request
        // carrying a schedule lands it in the same statement sequence as the
        // rest of the overrides.
        combos::update_combo_pricing_schedule(conn, combo_id, Some(schedule))?;
    }
    if let Some(discount_pct) = input.pricing_discount_pct {
        combos::update_combo_pricing_discount(conn, combo_id, discount_pct)?;
    }
    if let Some(overrides) = input.timeout_overrides.as_ref().filter(|o| !o.is_empty()) {
        // Validated already by `create_combo`; an empty object means "inherit
        // every phase" and is skipped instead of writing a pointless NULL.
        combos::update_combo_timeout_overrides(conn, combo_id, Some(overrides))?;
    }
    Ok(())
}

pub fn create_combo(conn: &Connection, input: &CreateComboInput) -> Result<ComboId> {
    let strategy =
        openproxy_types::combos::Strategy::parse(&input.strategy).map_err(CoreError::Validation)?;
    // 1 is the serial race window. `Strategy::Priority` ignores `race_size`
    // entirely, so this only matters for RoundRobin / Shuffle.
    let race_size = input.race_size.unwrap_or(1);
    // A schedule is validated before the combo exists: an unbillable tariff must
    // not leave a half-created combo behind for the operator to find and clean.
    if let Some(schedule) = input.pricing_schedule.as_ref() {
        schedule.validate()?;
    }
    if let Some(discount_pct) = input.pricing_discount_pct {
        openproxy_types::validate_pricing_discount_pct(discount_pct)?;
    }
    // Same rule for timeouts: reject an out-of-range phase before the row is
    // created, instead of leaving a combo whose override write failed.
    if let Some(overrides) = input.timeout_overrides.as_ref() {
        overrides.validate()?;
    }
    let combo_id = combos::create_combo(conn, &input.name, strategy, race_size)?;

    // Each override helper validates its own inputs and writes one UPDATE. A
    // validation failure leaves the combo created and surfaces the error, so the
    // operator can fix the input and re-POST or PATCH.
    apply_combo_overrides(conn, combo_id, input)?;
    Ok(combo_id)
}

/// Every combo.
pub fn list_combos(conn: &Connection) -> Result<Vec<openproxy_types::combos::Combo>> {
    combos::list_combos(conn)
}

/// Id + name only, for the "add sub-combo target" picker.
#[derive(Debug, Clone, Serialize)]
pub struct ComboSummary {
    pub id: i64,
    pub name: String,
}

/// Combos that are valid sub-combo targets of `combo_id`.
///
/// A combo is excluded when it is `combo_id` itself (no self-loop) or would close
/// a cycle. The cycle probe is [`combos::combo_in_chain`] with the same depth cap
/// as [`combos::add_target`], so the picker never offers a choice the API would
/// later reject. Results are id-ascending for a stable list.
pub fn list_valid_sub_combos(conn: &Connection, combo_id: ComboId) -> Result<Vec<ComboSummary>> {
    let all = combos::list_combos(conn)?;

    // Build reverse adjacency (`sub_combo_id -> parent combo_ids`) in a single
    // query, then run one bounded reverse BFS from `combo_id` to find every
    // combo from which `combo_id` is reachable within `MAX_SUB_COMBO_DEPTH` hops.
    let mut reverse_edges: std::collections::HashMap<i64, Vec<i64>> =
        std::collections::HashMap::new();
    {
        let mut stmt = conn
            .prepare_cached(
                "SELECT combo_id, sub_combo_id FROM combo_targets WHERE sub_combo_id IS NOT NULL",
            )
            .map_err(openproxy_db::error::map_db_error)?;
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))
            .map_err(openproxy_db::error::map_db_error)?;
        for row in rows {
            let (parent_id, sub_id) = row.map_err(openproxy_db::error::map_db_error)?;
            reverse_edges.entry(sub_id).or_default().push(parent_id);
        }
    }

    let mut excluded = std::collections::HashSet::new();
    excluded.insert(combo_id.0);
    let mut frontier = vec![combo_id.0];
    for _ in 0..openproxy_types::combos::MAX_SUB_COMBO_DEPTH {
        if frontier.is_empty() {
            break;
        }
        let mut next_frontier = Vec::new();
        for node in frontier {
            if let Some(parents) = reverse_edges.get(&node) {
                for &parent in parents {
                    if excluded.insert(parent) {
                        next_frontier.push(parent);
                    }
                }
            }
        }
        frontier = next_frontier;
    }

    let mut out = Vec::with_capacity(all.len());
    for c in all {
        if excluded.contains(&c.id.0) {
            continue;
        }
        out.push(ComboSummary {
            id: c.id.0,
            name: c.name,
        });
    }
    Ok(out)
}

/// Add a target to an existing combo, returning the new target id.
///
/// Existence checks are delegated to [`combos::add_target`], which also rejects
/// self-loops and would-be cycles via [`combos::combo_in_chain`].
pub fn add_target_to_combo(
    conn: &Connection,
    combo_id: ComboId,
    input: AddTargetInput,
) -> Result<ComboTargetId> {
    let provider = ProviderId::new(input.provider_id);
    combos::add_target(
        conn,
        combos::AddTargetInput {
            combo_id,
            provider_id: provider,
            account_id: input.account_id,
            model_row_id: input.model_row_id,
            sub_combo_id: input.sub_combo_id,
            priority_order: input.priority_order,
            description: input.description,
            selected_accounts: input.selected_accounts,
            reserve: input.reserve,
            client_profile: input
                .client_profile
                .map(openproxy_types::ClientProfile::validate_combo_override)
                .transpose()?,
        },
    )
}

/// Targets of a combo, ordered by `(priority_order ASC, id ASC)`.
pub fn list_combo_targets(
    conn: &Connection,
    combo_id: ComboId,
) -> Result<Vec<openproxy_types::combos::ComboTarget>> {
    combos::list_targets(conn, combo_id)
}

/// Targets enriched with the model display name, so the dashboard needs no
/// per-row `GET /admin/models` roundtrip. See [`combos::list_targets_with_model`].
pub fn list_combo_targets_with_model(
    conn: &Connection,
    combo_id: ComboId,
) -> Result<Vec<openproxy_types::combos::ComboTargetWithModel>> {
    combos::list_targets_with_model(conn, combo_id)
}

/// Delete a combo by id. Idempotent, and the FK cascade removes its targets.
pub fn delete_combo(conn: &Connection, id: ComboId) -> Result<()> {
    combos::delete_combo(conn, id)
}

/// Clone an existing combo and all its targets/prefixes.
pub fn clone_combo(
    conn: &mut Connection,
    source_combo_id: ComboId,
    override_name: Option<&str>,
) -> Result<ComboId> {
    combos::clone_combo(conn, source_combo_id, override_name)
}

/// Reject a `DELETE /admin/combos/9999/targets/1` whose target exists in another
/// combo. The target id alone is unique, so this is a URL-shape check.
///
/// A mismatch surfaces as [`CoreError::Validation`] because [`CoreError`] has no
/// dedicated variant, and the server maps that to HTTP 400.
fn ensure_target_in_combo(
    conn: &Connection,
    combo_id: ComboId,
    target_id: ComboTargetId,
) -> Result<()> {
    let belongs = combos::target_belongs_to_combo(conn, combo_id, target_id)?;
    if !belongs {
        return Err(CoreError::Validation(format!(
            "target {} not in combo {}",
            target_id.0, combo_id.0
        )));
    }
    Ok(())
}

pub fn delete_combo_target(
    conn: &Connection,
    combo_id: ComboId,
    target_id: ComboTargetId,
) -> Result<()> {
    ensure_target_in_combo(conn, combo_id, target_id)?;
    combos::delete_target(conn, target_id)
}

/// Renumber every `priority_order` of `combo_id` in one transaction to match
/// `ordered_ids`, so two targets can never briefly share a `priority_order`.
///
/// Rejected with [`CoreError::Validation`] when `ordered_ids` is not a
/// permutation of the combo's target ids.
///
/// Takes `&mut Connection` because [`combos::reorder_targets`] opens an
/// `IMMEDIATE` transaction; the handler passes the writer guard's `&mut`.
pub fn reorder_combo_targets(
    conn: &mut Connection,
    combo_id: ComboId,
    ordered_ids: &[ComboTargetId],
) -> Result<()> {
    combos::reorder_targets(conn, combo_id, ordered_ids)
}

/// Force-clear a target's cooldown, backing the dashboard's "Reset cooldown"
/// button: an operator who diagnosed the upstream issue clears a parked target
/// without waiting out `cooldown_secs`.
///
/// Cross-combo combinations surface as [`CoreError::Validation`].
pub fn clear_combo_target_cooldown(
    conn: &Connection,
    combo_id: ComboId,
    target_id: ComboTargetId,
) -> Result<()> {
    // deleting the target would also clear its cooldown through the cascade FK
    // on `target_cooldowns.combo_target_id`, but the intent here is to keep the
    // target, so clear the cooldown explicitly
    ensure_target_in_combo(conn, combo_id, target_id)?;
    openproxy_db::cooldowns::clear_cooldown(conn, target_id)
}

/// Update a combo's percentage discount `[0.0, 100.0)` applied to its official
/// list price.
pub fn update_combo_pricing_discount(
    conn: &Connection,
    combo_id: ComboId,
    discount_pct: f64,
) -> Result<()> {
    combos::update_combo_pricing_discount(conn, combo_id, discount_pct)
}
