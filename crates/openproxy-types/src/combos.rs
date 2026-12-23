pub use crate::config::CooldownMode;
use crate::ids::{AccountId, ComboId, ComboTargetId, ModelRowId, ProviderId};
use serde::{Deserialize, Serialize};

mod timeouts;
pub use timeouts::{ComboTimeoutOverrides, MAX_TIMEOUT_OVERRIDE_MS, MIN_TIMEOUT_OVERRIDE_MS};

pub const MAX_SUB_COMBO_DEPTH: u32 = 5;

impl_string_enum! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "snake_case")]
    pub enum Strategy {
        Priority => "priority",
        RoundRobin => "round_robin",
        Shuffle => "shuffle",
    }
    error: "strategy"
}

impl_string_enum! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
    #[serde(rename_all = "snake_case")]
    pub enum PriorityMode {
        #[default]
        Strict => "strict",
        Lkgp => "lkgp",
        Weighted => "weighted",
        LeastUsed => "least_used",
        P2c => "p2c",
        Decision => "decision",
    }
    error: "priority_mode"
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Combo {
    pub id: ComboId,
    pub name: String,
    pub strategy: Strategy,
    pub race_size: u8,
    #[serde(default)]
    pub preventive_rate_limit: bool,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<i64>,
    #[serde(default)]
    pub priority_mode: PriorityMode,
    #[serde(default)]
    pub cooldown_mode: CooldownMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_base_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_max_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_factor: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lkgp_exploration_rate: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection_window_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_timeout_ms: Option<u64>,
    /// Per-combo override for the input-modality gate. `None` inherits the
    /// global `[modality_routing] enabled` setting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modality_gate: Option<bool>,
    /// Per-combo response sanitization. When enabled, the `model` field is
    /// rewritten to the model the CLIENT requested (or `real_model_id` if set)
    /// and proprietary/reasoning metadata is stripped so the client receives a
    /// clean OpenAI payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sanitize_response: Option<bool>,
    /// Optional override for the `model` field returned to the client when
    /// response sanitization is enabled. When set, this string takes precedence
    /// over the client-requested model name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub real_model_id: Option<String>,
    /// When `sanitize_response` is enabled, controls whether internal reasoning metadata
    /// (`reasoning_content`, `reasoning_details`, `thought`, `thinking`) is stripped
    /// or passed through. Defaults to `false` (reasoning is passed through unless
    /// explicitly purged).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub purge_reasoning: Option<bool>,
    /// Per-combo list price, USD per 1M input tokens. When both price columns
    /// are set, requests routed through this combo are costed with them
    /// instead of the target model's price (many upstreams publish none).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing_input_per_1m: Option<f64>,
    /// Per-combo list price, USD per 1M output tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing_output_per_1m: Option<f64>,
    /// Per-combo list price, USD per 1M **cached** input tokens, in the same
    /// dollar unit as the other two rates. Optional and only meaningful
    /// alongside the input/output pair; `None` bills cache reads at the input
    /// rate, never at a percentage of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing_cached_per_1m: Option<f64>,
    /// Percentage discount in `[0.0, 100.0)` applied to the combo's official
    /// list price (flat `pricing_*` trio or resolved `pricing_schedule` band)
    /// to obtain the effective billed rate. `0.0` means no discount.
    #[serde(default)]
    pub pricing_discount_pct: f64,
    /// Time-of-day tariff for this combo. When present it wins over the flat
    /// `pricing_*` trio above — even when those are unset — and every request
    /// bills the band that covers its billing instant (see
    /// [`crate::pricing_schedule::PricingSchedule::rate_at`]). `None` keeps the
    /// flat price, i.e. the legacy behaviour.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing_schedule: Option<crate::pricing_schedule::PricingSchedule>,
    /// Per-combo phased timeout overrides, in milliseconds. A phase present
    /// here replaces the inherited global/model deadline for every request
    /// routed through this combo; an omitted phase keeps inheriting. `None`
    /// means the combo defines no overrides at all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_overrides: Option<Box<ComboTimeoutOverrides>>,
}

fn default_target_weight() -> i32 {
    1
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComboTargetSystemPrefix {
    pub id: i64,
    pub target_id: ComboTargetId,
    pub name: String,
    pub criteria: String,
    pub system_text: String,
    #[serde(default = "default_true")]
    pub active: bool,
    #[serde(default)]
    pub priority_order: i32,
    #[serde(default)]
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateSystemPrefixInput {
    pub name: String,
    pub criteria: String,
    pub system_text: String,
    #[serde(default = "default_true")]
    pub active: bool,
    #[serde(default)]
    pub priority_order: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateSystemPrefixInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub criteria: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority_order: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComboTarget {
    pub id: ComboTargetId,
    pub combo_id: ComboId,
    pub provider_id: ProviderId,
    pub account_id: Option<AccountId>,
    pub model_row_id: Option<ModelRowId>,
    pub sub_combo_id: Option<ComboId>,
    pub priority_order: i32,
    #[serde(default = "default_target_weight")]
    pub weight: i32,
    #[serde(default = "default_true")]
    pub active: bool,
    #[serde(default)]
    pub rate_limit_scope: crate::providers::RateLimitScope,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_mode: Option<crate::config::CooldownMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_base_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_max_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_factor: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_accounts: Option<Vec<AccountId>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_profile: Option<crate::ClientProfile>,
    #[serde(default)]
    pub reserve: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inherited_target_id: Option<ComboTargetId>,
}

impl Default for ComboTarget {
    fn default() -> Self {
        Self {
            id: ComboTargetId(0),
            combo_id: ComboId(0),
            provider_id: ProviderId::new(""),
            account_id: None,
            model_row_id: None,
            sub_combo_id: None,
            priority_order: 0,
            weight: 1,
            active: true,
            reserve: false,
            rate_limit_scope: crate::providers::RateLimitScope::Account,
            cooldown_mode: None,
            cooldown_base_secs: None,
            cooldown_max_secs: None,
            cooldown_factor: None,
            thinking_effort: None,
            description: None,
            selected_accounts: None,
            client_profile: None,
            inherited_target_id: None,
        }
    }
}

impl Default for Combo {
    fn default() -> Self {
        Self {
            id: ComboId(0),
            name: String::new(),
            strategy: Strategy::Priority,
            race_size: 1,
            preventive_rate_limit: false,
            created_at: String::new(),
            context_window: None,
            max_output_tokens: None,
            priority_mode: PriorityMode::Strict,
            cooldown_mode: CooldownMode::Flat,
            cooldown_base_secs: None,
            cooldown_max_secs: None,
            cooldown_factor: None,
            lkgp_exploration_rate: None,
            selection_window_secs: None,
            decision_model: None,
            decision_timeout_ms: None,
            modality_gate: None,
            sanitize_response: None,
            real_model_id: None,
            purge_reasoning: None,
            pricing_input_per_1m: None,
            pricing_output_per_1m: None,
            pricing_cached_per_1m: None,
            pricing_discount_pct: 0.0,
            pricing_schedule: None,
            timeout_overrides: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TargetExecutionId {
    pub target_id: ComboTargetId,
    pub account_id: Option<AccountId>,
}

impl TargetExecutionId {
    #[inline]
    pub const fn new(target_id: ComboTargetId, account_id: Option<AccountId>) -> Self {
        Self {
            target_id,
            account_id,
        }
    }

    #[inline]
    pub fn from_target(target: &ComboTarget) -> Self {
        Self {
            target_id: target.id,
            account_id: target.account_id,
        }
    }

    #[inline]
    pub fn matches_target(&self, target: &ComboTarget) -> bool {
        self.target_id == target.id
            && (self.account_id.is_none() || self.account_id == target.account_id)
    }
}

impl From<ComboTargetId> for TargetExecutionId {
    #[inline]
    fn from(id: ComboTargetId) -> Self {
        Self {
            target_id: id,
            account_id: None,
        }
    }
}

impl From<&ComboTarget> for TargetExecutionId {
    #[inline]
    fn from(target: &ComboTarget) -> Self {
        Self::from_target(target)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComboTargetWithModel {
    pub id: ComboTargetId,
    pub combo_id: ComboId,
    pub provider_id: ProviderId,
    pub account_id: Option<AccountId>,
    pub model_row_id: Option<ModelRowId>,
    pub sub_combo_id: Option<ComboId>,
    pub sub_combo_name: Option<Box<str>>,
    pub model_id: Box<str>,
    pub model_display_name: Option<Box<str>>,
    pub priority_order: i32,
    #[serde(default = "default_target_weight")]
    pub weight: i32,
    #[serde(default)]
    pub in_cooldown: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_until: Option<Box<str>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_reason: Option<Box<str>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_length: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<i64>,
    #[serde(default = "default_true")]
    pub active: bool,
    #[serde(default)]
    pub reserve: bool,
    #[serde(default = "default_true")]
    pub provider_active: bool,
    #[serde(default)]
    pub is_missing: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_mode: Option<crate::config::CooldownMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_base_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_max_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_factor: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_effort: Option<Box<str>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<Box<str>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_accounts: Option<Vec<AccountId>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_profile: Option<crate::ClientProfile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_client_profile: Option<crate::ClientProfile>,
    #[serde(default)]
    pub system_prefixes_count: usize,
}

/// Input for adding a target to a combo.
///
/// Exactly one of `model_row_id` (a flat target) or `sub_combo_id` (a combo-in-combo
/// target) must be provided.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AddTargetInput {
    pub combo_id: ComboId,
    pub provider_id: ProviderId,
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
    pub client_profile: Option<crate::ClientProfile>,
}

impl Combo {
    /// Returns `true` if cooldown is disabled at the combo level.
    #[inline]
    pub fn is_cooldown_disabled(&self) -> bool {
        self.cooldown_mode == CooldownMode::None || self.cooldown_base_secs == Some(0)
    }
}

impl ComboTarget {
    /// Claude Code is opt-in on the specific provider/model, never via a combo.
    /// A legacy target override cannot re-enable it after the model is cleared.
    pub fn effective_client_profile(
        &self,
        model: &crate::models::Model,
    ) -> Option<crate::ClientProfile> {
        use crate::ClientProfile::ClaudeCode;
        if self.provider_id.as_str() == "claude-code" {
            return None; // the native adapter always applies its own identity
        }
        let profile = model
            .client_profile
            .filter(|p| *p != ClaudeCode || model.provider_id == self.provider_id);
        self.client_profile.filter(|p| *p != ClaudeCode).or(profile)
    }

    /// Returns `true` if this target explicitly forces cooldown to disabled.
    #[inline]
    pub fn is_cooldown_forced_disabled(&self) -> bool {
        self.cooldown_mode == Some(crate::config::CooldownMode::None)
            || self.cooldown_base_secs == Some(0)
    }

    /// Returns `true` if this target's cooldown is disabled either explicitly
    /// on the target or inherited from the combo.
    #[inline]
    pub fn is_cooldown_disabled(&self, combo: &Combo) -> bool {
        self.is_cooldown_forced_disabled()
            || (self.cooldown_mode.is_none() && combo.is_cooldown_disabled())
    }

    /// Convenience constructor for test fixtures.
    pub fn test(provider: impl Into<ProviderId>) -> Self {
        Self {
            provider_id: provider.into(),
            ..Default::default()
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/combos.rs"]
mod tests;

/// Validates a combo percentage discount. Must be finite and in `[0.0, 100.0)`.
/// Normalizes `-0.0` to `0.0`.
///
/// # Errors
/// Returns [`crate::CoreError::Validation`] if the value is non-finite, negative,
/// or `>= 100.0`.
pub fn validate_pricing_discount_pct(discount_pct: f64) -> crate::Result<f64> {
    if !discount_pct.is_finite() || !(0.0..100.0).contains(&discount_pct) {
        return Err(crate::CoreError::Validation(format!(
            "pricing_discount_pct must be finite and in [0, 100), got {discount_pct}"
        )));
    }
    Ok(if discount_pct == 0.0 { 0.0 } else { discount_pct })
}

/// Applies a percentage discount in `[0.0, 100.0)` to a non-negative list rate.
///
/// Invalid or out-of-range discounts are clamped safely (non-finite or `<= 0.0`
/// yields `list_rate`; `>= 100.0` is never expected after validation and returns
/// `0.0`). Non-finite or non-positive list rates return `0.0`.
#[must_use]
pub fn apply_pricing_discount(list_rate: f64, discount_pct: f64) -> f64 {
    if !list_rate.is_finite() || list_rate <= 0.0 {
        return 0.0;
    }
    if !discount_pct.is_finite() || discount_pct <= 0.0 {
        return list_rate;
    }
    if discount_pct >= 100.0 {
        return 0.0;
    }
    let effective = list_rate * (1.0 - discount_pct / 100.0);
    if effective.is_finite() && effective > 0.0 {
        effective
    } else {
        0.0
    }
}
