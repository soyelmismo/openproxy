//! Per-phase timeouts for upstream requests.

use openproxy_adapters::upstream::ResolvedTimeouts;
use openproxy_types::ResultExt;
use openproxy_types::combos::ComboTimeoutOverrides;
use openproxy_types::error::Result;
use serde::{Deserialize, Serialize};
use std::time::Duration;

/// Final, fully-resolved timeouts for a single upstream request.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Timeouts {
    pub connect: Duration,
    pub request_send: Duration,
    pub ttft: Duration,
    pub idle_chunk: Duration,
    pub total: Duration,
}

impl Timeouts {
    /// Build a `Timeouts` from the system-default `TimeoutsConfig`.
    pub fn from_config(c: &openproxy_types::config::TimeoutsConfig) -> Self {
        Self {
            connect: Duration::from_millis(c.connect_ms),
            request_send: Duration::from_millis(c.request_send_ms),
            ttft: Duration::from_millis(c.ttft_ms),
            idle_chunk: Duration::from_millis(c.idle_chunk_ms),
            total: Duration::from_millis(c.total_ms),
        }
    }

    /// Map the pipeline-level `Timeouts` shape to the
    /// `upstream::profile::ResolvedTimeouts` shape used by
    /// `UpstreamClient::call`.
    pub fn as_resolved(&self) -> ResolvedTimeouts {
        ResolvedTimeouts {
            dns_ms: (self.connect.as_millis() as u64 / 2).max(1),
            dial_ms: self.connect.as_millis() as u64,
            tls_ms: self.connect.as_millis() as u64,
            write_ms: self.request_send.as_millis() as u64,
            headers_ms: self.ttft.as_millis() as u64,
            body_chunk_ms: self.idle_chunk.as_millis() as u64,
            total_ms: self.total.as_millis() as u64,
        }
    }

    /// Aplica solo los campos configurados, sobre los valores ya heredados.
    pub fn with_combo_overrides(mut self, overrides: Option<&ComboTimeoutOverrides>) -> Self {
        if let Some(o) = overrides {
            let fields = [
                (&mut self.connect, o.connect_ms),
                (&mut self.request_send, o.request_send_ms),
                (&mut self.ttft, o.ttft_ms),
                (&mut self.idle_chunk, o.idle_chunk_ms),
                (&mut self.total, o.total_ms),
            ];
            for (phase, ms) in fields {
                if let Some(ms) = ms {
                    *phase = Duration::from_millis(ms);
                }
            }
        }
        self
    }
}

/// Per-model override stored as JSON in `models.timeout_overrides_json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ModelTimeoutOverrides {
    pub ttft_ms: Option<u64>,
    pub idle_chunk_ms: Option<u64>,
}

impl ModelTimeoutOverrides {
    /// Parse a JSON column value into overrides. `None` or empty string means "no overrides".
    pub fn from_json(s: Option<&str>) -> Result<Self> {
        match s {
            None | Some("") => Ok(Self::default()),
            Some(s) => Ok(serde_json::from_str(s).ctx_parse("model timeout_overrides_json")?),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.ttft_ms.is_none() && self.idle_chunk_ms.is_none()
    }
}

/// Minimum TTFT and idle chunk timeout (in milliseconds) for Antigravity upstream requests.
/// Thinking models and long reasoning traces on Google Cloud Code require at least 120s
/// to prevent premature timeouts during generation.
pub const ANTIGRAVITY_MIN_TIMEOUT_MS: u64 = 120_000;

/// Enforce minimum timeouts for Antigravity without clipping larger budgets.
pub fn apply_antigravity_floor(mut timeouts: Timeouts) -> Timeouts {
    let min_dur = Duration::from_millis(ANTIGRAVITY_MIN_TIMEOUT_MS);
    if timeouts.ttft < min_dur {
        timeouts.ttft = min_dur;
    }
    if timeouts.idle_chunk < min_dur {
        timeouts.idle_chunk = min_dur;
    }
    if timeouts.total < min_dur {
        timeouts.total = min_dur;
    }
    timeouts
}

/// Minimum idle chunk timeout (in milliseconds) for Codex upstream requests.
/// Codex Responses models do not emit real-time reasoning token heartbeats and
/// can pause server-side between reasoning items and the first output/tool delta
/// (upstream `codex-rs` defaults to 300s).
pub const CODEX_MIN_IDLE_CHUNK_MS: u64 = 180_000;

/// Enforce minimum idle chunk (and total) timeouts for Codex without clipping
/// larger budgets or inflating TTFT.
pub fn apply_codex_floor(mut timeouts: Timeouts) -> Timeouts {
    let min_dur = Duration::from_millis(CODEX_MIN_IDLE_CHUNK_MS);
    if timeouts.idle_chunk < min_dur {
        timeouts.idle_chunk = min_dur;
    }
    if timeouts.total < min_dur {
        timeouts.total = min_dur;
    }
    timeouts
}

/// Resolve the final timeouts for a request by applying 2-level precedence.
pub fn resolve(defaults: &Timeouts, model_overrides: Option<&ModelTimeoutOverrides>) -> Timeouts {
    // Model overrides win; unset fields keep the system default.
    let mut t = *defaults;
    if let Some(m) = model_overrides {
        if let Some(ms) = m.ttft_ms {
            t.ttft = Duration::from_millis(ms);
        }
        if let Some(ms) = m.idle_chunk_ms {
            t.idle_chunk = Duration::from_millis(ms);
        }
    }
    t
}

#[cfg(test)]
#[path = "../tests/unit/timeouts.rs"]
mod tests;
