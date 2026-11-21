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
mod tests {
    use super::*;

    #[test]
    fn test_timeout_resolution() {
        let defaults = Timeouts {
            connect: Duration::from_millis(100),
            request_send: Duration::from_millis(200),
            ttft: Duration::from_millis(300),
            idle_chunk: Duration::from_millis(400),
            total: Duration::from_millis(500),
        };

        let resolved = resolve(&defaults, None);
        assert_eq!(resolved.ttft, Duration::from_millis(300));
        assert_eq!(resolved.idle_chunk, Duration::from_millis(400));

        let overrides = ModelTimeoutOverrides {
            ttft_ms: Some(1000),
            idle_chunk_ms: None,
        };
        let resolved2 = resolve(&defaults, Some(&overrides));
        assert_eq!(resolved2.ttft, Duration::from_secs(1));
        assert_eq!(resolved2.idle_chunk, Duration::from_millis(400));
    }

    #[test]
    fn combo_timeout_overrides_replace_only_explicit_phases() {
        let defaults = Timeouts::from_config(&openproxy_types::config::TimeoutsConfig::default());
        let model = ModelTimeoutOverrides {
            ttft_ms: Some(15_000),
            idle_chunk_ms: Some(16_000),
        };
        let inherited = apply_antigravity_floor(resolve(&defaults, Some(&model)));
        let resolved = inherited
            .with_combo_overrides(Some(&ComboTimeoutOverrides {
                connect_ms: Some(1),
                request_send_ms: Some(3000),
                ttft_ms: Some(10_000),
                total_ms: Some(25_000),
                ..Default::default()
            }))
            .as_resolved();
        assert_eq!(resolved.dns_ms, 1);
        assert_eq!(resolved.dial_ms, 1);
        assert_eq!(resolved.tls_ms, 1);
        assert_eq!(resolved.write_ms, 3000);
        assert_eq!(resolved.headers_ms, 10_000);
        assert_eq!(resolved.body_chunk_ms, ANTIGRAVITY_MIN_TIMEOUT_MS);
        assert_eq!(resolved.total_ms, 25_000);
        assert_eq!(inherited.with_combo_overrides(None).ttft, inherited.ttft);
        assert_eq!(
            resolve(&defaults, Some(&model)).ttft,
            Duration::from_secs(15)
        );
    }

    #[test]
    fn test_model_timeout_overrides_from_json() {
        let overrides = ModelTimeoutOverrides::from_json(None).unwrap();
        assert!(overrides.is_empty());
        assert_eq!(overrides.ttft_ms, None);
        assert_eq!(overrides.idle_chunk_ms, None);

        let overrides = ModelTimeoutOverrides::from_json(Some("")).unwrap();
        assert!(overrides.is_empty());

        let overrides =
            ModelTimeoutOverrides::from_json(Some(r#"{"ttft_ms": 1000, "idle_chunk_ms": 2000}"#))
                .unwrap();
        assert!(!overrides.is_empty());
        assert_eq!(overrides.ttft_ms, Some(1000));
        assert_eq!(overrides.idle_chunk_ms, Some(2000));

        let overrides = ModelTimeoutOverrides::from_json(Some(r#"{"ttft_ms": 1000}"#)).unwrap();
        assert!(!overrides.is_empty());
        assert_eq!(overrides.ttft_ms, Some(1000));
        assert_eq!(overrides.idle_chunk_ms, None);

        let overrides = ModelTimeoutOverrides::from_json(Some(r#"{"ttft_ms": "not an int"}"#));
        assert!(overrides.is_err());
    }

    #[test]
    fn test_apply_antigravity_floor_lifts_below_120s() {
        let low_timeouts = Timeouts {
            connect: Duration::from_millis(5_000),
            request_send: Duration::from_millis(10_000),
            ttft: Duration::from_millis(6_000),
            idle_chunk: Duration::from_millis(30_000),
            total: Duration::from_millis(60_000),
        };
        let floored = apply_antigravity_floor(low_timeouts);
        assert_eq!(floored.connect, Duration::from_millis(5_000));
        assert_eq!(floored.request_send, Duration::from_millis(10_000));
        assert_eq!(
            floored.ttft,
            Duration::from_millis(ANTIGRAVITY_MIN_TIMEOUT_MS)
        );
        assert_eq!(
            floored.idle_chunk,
            Duration::from_millis(ANTIGRAVITY_MIN_TIMEOUT_MS)
        );
        assert_eq!(
            floored.total,
            Duration::from_millis(ANTIGRAVITY_MIN_TIMEOUT_MS)
        );
    }

    #[test]
    fn test_apply_antigravity_floor_preserves_larger_budgets() {
        let large_timeouts = Timeouts {
            connect: Duration::from_millis(5_000),
            request_send: Duration::from_millis(10_000),
            ttft: Duration::from_millis(180_000),
            idle_chunk: Duration::from_millis(240_000),
            total: Duration::from_millis(600_000),
        };
        let floored = apply_antigravity_floor(large_timeouts);
        assert_eq!(floored.ttft, Duration::from_millis(180_000));
        assert_eq!(floored.idle_chunk, Duration::from_millis(240_000));
        assert_eq!(floored.total, Duration::from_millis(600_000));
    }
}
