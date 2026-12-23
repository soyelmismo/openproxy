use openproxy_types::{CoreError, UpdateField};
use serde_json::Value;

use crate::error::ApiError;

/// Parse an optional tri-state field using a custom parser for the inner value.
///
/// - Key absent: `Ok(UpdateField::Ignore)`
/// - Key null: `Ok(UpdateField::Reset)`
/// - Key present: calls `f(value)` which should return `Ok(T)` or `Err(ApiError)`
pub fn parse_tristate_with<'a, T>(
    body: &'a Value,
    field: &str,
    f: impl FnOnce(&'a Value) -> Result<T, ApiError>,
) -> Result<UpdateField<T>, ApiError> {
    match body.get(field) {
        None => Ok(UpdateField::Ignore),
        Some(v) if v.is_null() => Ok(UpdateField::Reset),
        Some(v) => f(v).map(UpdateField::Set),
    }
}

/// Parse a nullable string field into `UpdateField<&'a str>`.
pub fn parse_nullable_str<'a>(
    body: &'a Value,
    field: &str,
) -> Result<UpdateField<&'a str>, ApiError> {
    parse_tristate_with(body, field, |v| {
        v.as_str().ok_or_else(|| {
            ApiError(CoreError::Validation(format!(
                "{field} must be a string or null, got {v}"
            )))
        })
    })
}

/// Parse a nullable non-negative integer into `UpdateField<u64>`.
pub fn parse_nullable_u64(body: &Value, field: &str) -> Result<UpdateField<u64>, ApiError> {
    parse_tristate_with(body, field, |v| {
        v.as_u64().ok_or_else(|| {
            ApiError(CoreError::Validation(format!(
                "{field} must be a non-negative integer or null"
            )))
        })
    })
}

/// Parse a nullable integer into `UpdateField<i64>`.
pub fn parse_nullable_i64(body: &Value, field: &str) -> Result<UpdateField<i64>, ApiError> {
    parse_tristate_with(body, field, |v| {
        v.as_i64().ok_or_else(|| {
            ApiError(CoreError::Validation(format!(
                "{field} must be null or an integer"
            )))
        })
    })
}

/// Parse a nullable float into `UpdateField<f64>`.
pub fn parse_nullable_f64(body: &Value, field: &str) -> Result<UpdateField<f64>, ApiError> {
    parse_tristate_with(body, field, |v| {
        v.as_f64().ok_or_else(|| {
            ApiError(CoreError::Validation(format!(
                "{field} must be a number in [0.0, 1.0] or null"
            )))
        })
    })
}

/// Parse a nullable boolean into `UpdateField<bool>`.
pub fn parse_nullable_bool(body: &Value, field: &str) -> Result<UpdateField<bool>, ApiError> {
    parse_tristate_with(body, field, |v| {
        v.as_bool().ok_or_else(|| {
            ApiError(CoreError::Validation(format!(
                "{field} must be a boolean or null, got {v}"
            )))
        })
    })
}

/// Parse an optional integer property bounded to `i32` range.
///
/// - Field absent: `Ok(None)`
/// - Field present: must be integer and within `min..=max`.
pub fn parse_bounded_i32(
    body: &Value,
    field: &str,
    min: i64,
    max: i64,
    range_err_msg: impl FnOnce(i64) -> String,
) -> Result<Option<i32>, ApiError> {
    let Some(v) = body.get(field) else {
        return Ok(None);
    };
    let val_i64 = v.as_i64().ok_or_else(|| {
        ApiError(CoreError::Validation(format!(
            "{field} must be an integer when present"
        )))
    })?;
    if !(min..=max).contains(&val_i64) {
        return Err(ApiError(CoreError::Validation(range_err_msg(val_i64))));
    }
    Ok(Some(val_i64 as i32))
}

/// Parse an optional boolean property.
///
/// - Field absent: `Ok(None)`
/// - Field present: must be a bool.
pub fn parse_optional_bool(body: &Value, field: &str) -> Result<Option<bool>, ApiError> {
    let Some(v) = body.get(field) else {
        return Ok(None);
    };
    v.as_bool().map(Some).ok_or_else(|| {
        ApiError(CoreError::Validation(format!(
            "{field} must be a boolean when present"
        )))
    })
}

pub fn parse_target_priority_order(body: &Value) -> Result<Option<i32>, ApiError> {
    parse_bounded_i32(
        body,
        "priority_order",
        i64::from(i32::MIN),
        i64::from(i32::MAX),
        |p| format!("priority_order out of i32 range: {p}"),
    )
}

pub fn parse_target_weight(body: &Value) -> Result<Option<i32>, ApiError> {
    parse_bounded_i32(body, "weight", 1, i64::from(i32::MAX), |w| {
        format!(
            "weight must be a positive i32 (1..={}), got {}",
            i32::MAX,
            w
        )
    })
}

pub struct ComboTargetUpdates<'a> {
    pub priority_order: Option<i32>,
    pub weight: Option<i32>,
    pub active: Option<bool>,
    pub reserve: Option<bool>,
    pub cooldown_mode: UpdateField<&'a str>,
    pub cooldown_base_secs: UpdateField<u64>,
    pub cooldown_max_secs: UpdateField<u64>,
    pub cooldown_factor: UpdateField<u32>,
    pub thinking_effort: UpdateField<&'a str>,
    pub description: UpdateField<&'a str>,
    pub selected_accounts: UpdateField<Option<String>>,
    pub client_profile: UpdateField<&'a str>,
}

impl ComboTargetUpdates<'_> {
    pub fn is_empty(&self) -> bool {
        self.priority_order.is_none()
            && self.weight.is_none()
            && self.active.is_none()
            && self.reserve.is_none()
            && self.cooldown_mode.is_ignore()
            && self.cooldown_base_secs.is_ignore()
            && self.cooldown_max_secs.is_ignore()
            && self.cooldown_factor.is_ignore()
            && self.thinking_effort.is_ignore()
            && self.description.is_ignore()
            && self.selected_accounts.is_ignore()
            && self.client_profile.is_ignore()
    }
}

pub fn parse_combo_target_updates(body: &Value) -> Result<ComboTargetUpdates<'_>, ApiError> {
    let priority_order = parse_target_priority_order(body)?;
    let weight = parse_target_weight(body)?;
    let active = parse_optional_bool(body, "active")?;
    let reserve = parse_optional_bool(body, "reserve")?;
    let cooldown_mode = parse_nullable_str(body, "cooldown_mode")?;
    let cooldown_base_secs = parse_nullable_u64(body, "cooldown_base_secs")?;
    let cooldown_max_secs = parse_nullable_u64(body, "cooldown_max_secs")?;
    let cooldown_factor = parse_nullable_u64(body, "cooldown_factor")?.map(|f| f as u32);
    let thinking_effort = parse_nullable_str(body, "thinking_effort")?;
    let description = parse_nullable_str(body, "description")?;

    let selected_accounts = match body.get("selected_accounts") {
        None => UpdateField::Ignore,
        Some(Value::Null) => UpdateField::Reset,
        Some(Value::Array(arr)) => {
            let ids: Result<Vec<i64>, _> = arr
                .iter()
                .map(|v| {
                    v.as_i64().ok_or_else(|| {
                        ApiError(CoreError::Validation(
                            "selected_accounts must contain integers".into(),
                        ))
                    })
                })
                .collect();
            let ids = ids?;
            let json = serde_json::to_string(&ids).map_err(|e| {
                ApiError(CoreError::Validation(format!(
                    "failed to serialize selected_accounts: {e}"
                )))
            })?;
            UpdateField::Set(Some(json))
        }
        Some(_) => {
            return Err(ApiError(CoreError::Validation(
                "selected_accounts must be an array or null".into(),
            )));
        }
    };

    let client_profile = match parse_nullable_str(body, "client_profile")? {
        UpdateField::Set(value) => {
            let profile = value
                .parse::<openproxy_types::ClientProfile>()
                .map_err(|e| ApiError(CoreError::Validation(e)))?;
            UpdateField::Set(profile.validate_combo_override()?.as_str())
        }
        other => other,
    };

    let updates = ComboTargetUpdates {
        priority_order,
        weight,
        active,
        reserve,
        cooldown_mode,
        cooldown_base_secs,
        cooldown_max_secs,
        cooldown_factor,
        thinking_effort,
        description,
        selected_accounts,
        client_profile,
    };

    if updates.is_empty() {
        return Err(ApiError(CoreError::Validation(
            "missing update fields in request body".into(),
        )));
    }
    Ok(updates)
}

#[cfg(test)]
#[path = "../../../tests/unit/handlers__admin__helpers.rs"]
mod tests;
