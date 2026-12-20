//! Row mapping and query projections for combos.

use openproxy_types::ProviderId;
use openproxy_types::combos::{Combo, ComboTarget, ComboTargetWithModel, PriorityMode, Strategy};
use openproxy_types::config::CooldownMode;
use openproxy_types::ids::{AccountId, ComboId, ComboTargetId, ModelRowId};
use rusqlite::Row;

crate::def_table_select!(
    combo_select,
    "combos",
    "id, name, strategy, race_size, created_at, context_window, \
     priority_mode, cooldown_mode, cooldown_base_secs, cooldown_max_secs, \
     cooldown_factor, lkgp_exploration_rate, selection_window_secs, \
     COALESCE(preventive_rate_limit, 0), decision_model, decision_timeout_ms, \
     max_output_tokens, modality_gate, sanitize_response, real_model_id, \
     purge_reasoning, pricing_input_per_1m, pricing_output_per_1m, \
     pricing_cached_per_1m, pricing_schedule, timeout_overrides, \
     COALESCE(pricing_discount_pct, 0.0)"
);
pub(crate) use combo_select;

crate::def_table_select!(
    combo_target_select,
    "combo_targets ct INNER JOIN providers p ON p.id = ct.provider_id",
    "ct.id, ct.combo_id, ct.provider_id, ct.account_id, ct.model_row_id, \
     ct.sub_combo_id, ct.priority_order, ct.weight, p.rate_limit_scope, ct.active, \
     ct.cooldown_mode, ct.cooldown_base_secs, ct.cooldown_max_secs, ct.cooldown_factor, \
     ct.thinking_effort, ct.description, ct.selected_accounts, ct.client_profile, ct.reserve"
);
pub(crate) use combo_target_select;

/// Shared `LEFT JOIN (...) mc` subquery computing active model-level cooldowns
/// across all combo targets sharing a `model_row_id`.
macro_rules! model_cooldown_join_sql {
    () => {
        "LEFT JOIN ( \
             SELECT ct2.model_row_id, MAX(tc2.cooldown_until) as model_cooldown_until \
             FROM target_cooldowns tc2 \
             INNER JOIN combo_targets ct2 ON ct2.id = tc2.combo_target_id \
             WHERE ct2.model_row_id IS NOT NULL \
               AND datetime(tc2.cooldown_until) > datetime('now') \
             GROUP BY ct2.model_row_id \
         ) mc ON mc.model_row_id = ct.model_row_id"
    };
    (with_reason) => {
        "LEFT JOIN ( \
             SELECT ct2.model_row_id, MAX(tc2.cooldown_until) as model_cooldown_until, MAX(tc2.reason) as model_cooldown_reason \
             FROM target_cooldowns tc2 \
             INNER JOIN combo_targets ct2 ON ct2.id = tc2.combo_target_id \
             WHERE ct2.model_row_id IS NOT NULL \
               AND datetime(tc2.cooldown_until) > datetime('now') \
             GROUP BY ct2.model_row_id \
         ) mc ON mc.model_row_id = ct.model_row_id"
    };
}
pub(crate) use model_cooldown_join_sql;

crate::def_table_select!(
    combo_target_with_model_select,
    concat!(
        "combo_targets ct \
         LEFT JOIN providers p ON p.id = ct.provider_id \
         LEFT JOIN models m ON m.id = ct.model_row_id \
         LEFT JOIN combos sc ON sc.id = ct.sub_combo_id \
         LEFT JOIN target_cooldowns tc ON tc.combo_target_id = ct.id ",
        model_cooldown_join_sql!(with_reason)
    ),
    "ct.id, ct.combo_id, ct.provider_id, ct.account_id, ct.model_row_id, \
     ct.sub_combo_id, sc.name as sub_combo_name, \
     COALESCE(m.model_id, ct.upstream_model_id, ''), m.display_name, ct.priority_order, \
     COALESCE(tc.cooldown_until, mc.model_cooldown_until), \
     CASE WHEN (tc.cooldown_until IS NOT NULL AND datetime(tc.cooldown_until) > datetime('now')) \
               OR mc.model_cooldown_until IS NOT NULL \
          THEN 1 ELSE 0 END as in_cooldown, \
     COALESCE(tc.reason, mc.model_cooldown_reason), \
     m.context_length, \
     m.max_output_tokens, \
     ct.weight, \
     COALESCE(p.active, 0) as provider_active, \
     ct.active, \
     ct.cooldown_mode, \
     ct.cooldown_base_secs, \
     ct.cooldown_max_secs, \
     ct.cooldown_factor, \
     ct.thinking_effort, \
     ct.description, \
     ct.selected_accounts, \
     (SELECT COUNT(*) FROM combo_target_system_prefixes ctsp WHERE ctsp.target_id = ct.id AND ctsp.active = 1) as system_prefixes_count, \
     ct.client_profile, \
     m.client_profile as model_client_profile, \
     ct.reserve"
);
pub(crate) use combo_target_with_model_select;

crate::def_table_select!(model_provider_id_select, "models", "provider_id");
pub(crate) use model_provider_id_select;

crate::def_table_select!(model_upstream_id_select, "models", "model_id");
pub(crate) use model_upstream_id_select;

crate::def_table_select!(combo_context_window_select, "combos", "context_window");
pub(crate) use combo_context_window_select;

crate::def_table_select!(
    combo_max_output_tokens_select,
    "combos",
    "max_output_tokens"
);
pub(crate) use combo_max_output_tokens_select;

crate::def_table_select!(combo_target_ids_select, "combo_targets", "id");
pub(crate) use combo_target_ids_select;

crate::def_table_select!(
    combo_target_model_sub_select,
    "combo_targets ct \
     LEFT JOIN providers p ON p.id = ct.provider_id \
     LEFT JOIN models m ON m.id = ct.model_row_id",
    "ct.model_row_id, ct.sub_combo_id, m.context_length, COALESCE(m.model_id, ''), m.max_output_tokens"
);
pub(crate) use combo_target_model_sub_select;

crate::def_table_select!(account_healthy_ids_select, "accounts", "id");
pub(crate) use account_healthy_ids_select;

/// Decode a nullable JSON column into a boxed value.
///
/// The overrides are stored boxed in [`Combo`] (they are optional on almost
/// every combo), so the row mapper needs the boxed shape rather than the plain
/// `@opt_json` expansion.
fn opt_box_json<T: serde::de::DeserializeOwned>(
    row: &Row<'_>,
    idx: usize,
) -> rusqlite::Result<Option<Box<T>>> {
    let raw: Option<String> = row.get(idx)?;
    Ok(raw
        .and_then(|s| serde_json::from_str::<T>(&s).ok())
        .map(Box::new))
}

pub(crate) fn row_to_combo(row: &Row<'_>) -> rusqlite::Result<Combo> {
    let race_size: u8 = crate::map_row_fields!(row, @u8(3));
    if !(1..=8).contains(&race_size) {
        return Err(rusqlite::Error::FromSqlConversionFailure(
            3,
            rusqlite::types::Type::Integer,
            Box::from(format!("race_size out of range: {race_size}")),
        ));
    }

    crate::map_row_struct!(row, Combo {
        id: @id(0, ComboId),
        name: 1,
        strategy: @enum_parse(2, Strategy),
        race_size: @expr(race_size),
        created_at: 4,
        context_window: 5,
        priority_mode: @enum_or_default(6, PriorityMode),
        cooldown_mode: @enum_or_default(7, CooldownMode),
        cooldown_base_secs: @opt_u64(8),
        cooldown_max_secs: @opt_u64(9),
        cooldown_factor: @opt_u32(10),
        lkgp_exploration_rate: 11,
        selection_window_secs: @opt_u64(12),
        preventive_rate_limit: @bool(13),
        decision_model: 14,
        decision_timeout_ms: @opt_u64(15),
        max_output_tokens: 16,
        modality_gate: @opt_bool(17),
        sanitize_response: @opt_bool(18),
        real_model_id: 19,
        purge_reasoning: @opt_bool(20),
        pricing_input_per_1m: 21,
        pricing_output_per_1m: 22,
        pricing_cached_per_1m: 23,
        pricing_discount_pct: 26,
        pricing_schedule: @opt_json(24, openproxy_types::pricing_schedule::PricingSchedule),
        timeout_overrides: @expr(
            opt_box_json::<openproxy_types::combos::ComboTimeoutOverrides>(row, 25)?
        ),
    })
}

pub fn row_to_target(row: &Row<'_>) -> rusqlite::Result<ComboTarget> {
    crate::map_row_struct!(row, ComboTarget {
        id: @id(0, ComboTargetId),
        combo_id: @id(1, ComboId),
        provider_id: @id_str(2, ProviderId),
        account_id: @opt_id(3, AccountId),
        model_row_id: @opt_id(4, ModelRowId),
        sub_combo_id: @opt_id(5, ComboId),
        priority_order: 6,
        weight: @opt_default(7, i32, 1),
        rate_limit_scope: @enum_parse(8, openproxy_types::RateLimitScope),
        active: @opt_default(9, bool, true),
        cooldown_mode: @opt_enum_parse(10, CooldownMode),
        cooldown_base_secs: @opt_u64(11),
        cooldown_max_secs: @opt_u64(12),
        cooldown_factor: @opt_u32(13),
        thinking_effort: 14,
        description: 15,
        selected_accounts: @opt_json(16, Vec<AccountId>),
        client_profile: @opt_enum_parse(17, openproxy_types::ClientProfile),
        reserve: @opt_default(18, bool, false),
        inherited_target_id: @none(),
    })
}

pub(crate) fn row_to_target_with_model(row: &Row<'_>) -> rusqlite::Result<ComboTargetWithModel> {
    let model_row_id: Option<ModelRowId> = crate::map_row_fields!(row, @opt_id(4, ModelRowId));
    let sub_combo_id: Option<ComboId> = crate::map_row_fields!(row, @opt_id(5, ComboId));
    let is_missing = sub_combo_id.is_none() && model_row_id.is_none();

    crate::map_row_struct!(row, ComboTargetWithModel {
        id: @id(0, ComboTargetId),
        combo_id: @id(1, ComboId),
        provider_id: @id_str(2, ProviderId),
        account_id: @opt_id(3, AccountId),
        model_row_id: @expr(model_row_id),
        sub_combo_id: @expr(sub_combo_id),
        sub_combo_name: @opt_box_str(6),
        model_id: @box_str(7),
        model_display_name: @opt_box_str(8),
        priority_order: 9,
        weight: @opt_default(15, i32, 1),
        in_cooldown: @bool(11),
        cooldown_until: @opt_box_str(10),
        cooldown_reason: @opt_box_str(12),
        context_length: 13,
        max_output_tokens: 14,
        active: @opt_default(17, bool, true),
        provider_active: @bool(16),
        is_missing: @expr(is_missing),
        cooldown_mode: @opt_enum_parse(18, CooldownMode),
        cooldown_base_secs: @opt_u64(19),
        cooldown_max_secs: @opt_u64(20),
        cooldown_factor: @opt_u32(21),
        thinking_effort: @opt_box_str(22),
        description: @opt_box_str(23),
        selected_accounts: @opt_json(24, Vec<AccountId>),
        system_prefixes_count: @opt_usize(25),
        client_profile: @opt_enum_parse(26, openproxy_types::ClientProfile),
        model_client_profile: @opt_enum_parse(27, openproxy_types::ClientProfile),
        reserve: @opt_default(28, bool, false),
    })
}

impl crate::crud::FromRow for Combo {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        row_to_combo(row)
    }
}

impl crate::crud::FromRow for ComboTarget {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        row_to_target(row)
    }
}

impl crate::crud::FromRow for ComboTargetWithModel {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        row_to_target_with_model(row)
    }
}
