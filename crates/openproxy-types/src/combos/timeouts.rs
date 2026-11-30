//! Per-combo phased timeout overrides.
//!
//! A combo normally inherits the global `[timeouts]` budget (and, for TTFT and
//! idle-chunk, the model's own overrides). A combo may instead pin one or more
//! phases for every request routed through it: this module is the pure JSON
//! contract persisted in `combos.timeout_overrides`.
//!
//! Every phase is optional; an omitted phase keeps inheriting. `{}` is defined
//! to mean exactly the same as no overrides at all, so the persistence and API
//! boundaries normalize it to `None` instead of storing an empty object.
//!
//! All values are milliseconds. The upper bound (one hour) keeps a typo from
//! pinning a request for a day; the lower bound rejects `0`, which would abort
//! every attempt before it starts.

use crate::error::{CoreError, Result};
use serde::{Deserialize, Serialize};

/// Minimum accepted value for a configured phase, in milliseconds.
pub const MIN_TIMEOUT_OVERRIDE_MS: u64 = 1;

/// Maximum accepted value for a configured phase, in milliseconds (one hour).
pub const MAX_TIMEOUT_OVERRIDE_MS: u64 = 3_600_000;

/// Per-combo phased timeouts, in milliseconds.
///
/// `Copy` so the pipeline can pass a resolved override set by value; every
/// field is optional and unset fields inherit the next level of precedence.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComboTimeoutOverrides {
    /// TCP/TLS connect deadline per upstream attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connect_ms: Option<u64>,
    /// Deadline to write the full request body to the upstream.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_send_ms: Option<u64>,
    /// Streaming only: deadline from request sent to the first useful event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ttft_ms: Option<u64>,
    /// Streaming only: maximum idle gap after the first useful event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_chunk_ms: Option<u64>,
    /// Wall-clock deadline for the whole attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_ms: Option<u64>,
    /// Opt-in wall-clock budget before any response bytes, across every try.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotation_budget_ms: Option<u64>,
}

impl ComboTimeoutOverrides {
    /// True when no phase is pinned: the combo inherits every timeout.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.connect_ms.is_none()
            && self.request_send_ms.is_none()
            && self.ttft_ms.is_none()
            && self.idle_chunk_ms.is_none()
            && self.total_ms.is_none()
            && self.rotation_budget_ms.is_none()
    }

    /// Collapse `{}` to `None`: both mean "inherit every phase".
    #[must_use]
    pub fn normalized(self) -> Option<Self> {
        (!self.is_empty()).then_some(self)
    }

    /// Reject a pinned phase outside `1..=3_600_000` ms.
    pub fn validate(&self) -> Result<()> {
        for (name, value) in [
            ("connect_ms", self.connect_ms),
            ("request_send_ms", self.request_send_ms),
            ("ttft_ms", self.ttft_ms),
            ("idle_chunk_ms", self.idle_chunk_ms),
            ("total_ms", self.total_ms),
            ("rotation_budget_ms", self.rotation_budget_ms),
        ] {
            let Some(value) = value else { continue };
            if !(MIN_TIMEOUT_OVERRIDE_MS..=MAX_TIMEOUT_OVERRIDE_MS).contains(&value) {
                return Err(CoreError::Validation(format!(
                    "timeout_overrides.{name} must be in {MIN_TIMEOUT_OVERRIDE_MS}..={MAX_TIMEOUT_OVERRIDE_MS} ms, got {value}"
                )));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "../../tests/unit/combos__timeouts.rs"]
mod tests;
