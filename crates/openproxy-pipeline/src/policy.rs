use openproxy_types::OpenAIRequest;
use openproxy_types::combos::Combo;
use openproxy_types::models::Model;
use std::sync::Arc;

/// Centralized resolution of overrides across Client Request -> Root Combo -> Subcombo -> Target -> Model.
///
/// Ensures all target formats (OpenAI, Anthropic, Gemini, Responses, etc.) receive a consistently
/// normalized request and model representation without ad-hoc mutations or leaky dialect defaults.
#[derive(Debug, Clone, Default)]
pub struct EffectiveTargetPolicy {
    /// Effective maximum output tokens cap (in tokens).
    pub max_output_tokens: Option<u32>,
    /// Effective context window (in tokens).
    pub context_window: Option<i64>,
    /// Thinking effort (e.g. "low", "medium", "high", "max").
    pub thinking_effort: Option<String>,
}

impl EffectiveTargetPolicy {
    /// Resolve the effective policy for a target execution step.
    ///
    /// Precedence hierarchy:
    /// 1. If Root Combo defines `max_output_tokens`, it sets the ceiling, clamped by the target Model's declared ceiling.
    /// 2. If Root Combo has no cap, the Model's declared ceiling applies.
    /// 3. Target's thinking effort overrides default when present.
    pub fn resolve(
        combo: Option<&Combo>,
        target: &openproxy_types::ComboTarget,
        model: &Model,
    ) -> Self {
        let max_output_tokens = match (
            combo.and_then(|c| c.max_output_tokens),
            model.max_output_tokens,
        ) {
            (Some(combo_cap), Some(model_cap)) if combo_cap > 0 && model_cap > 0 => {
                let clamped = combo_cap.min(model_cap);
                Some(clamped.min(i64::from(u32::MAX)) as u32)
            }
            (Some(combo_cap), _) if combo_cap > 0 => {
                Some(combo_cap.min(i64::from(u32::MAX)) as u32)
            }
            (_, Some(model_cap)) if model_cap > 0 => {
                Some(model_cap.min(i64::from(u32::MAX)) as u32)
            }
            _ => None,
        };

        let context_window = combo
            .and_then(|c| c.context_window)
            .or(model.context_length);
        let thinking_effort = target.thinking_effort.clone();

        Self {
            max_output_tokens,
            context_window,
            thinking_effort,
        }
    }

    /// Produce an effective `Model` clone reflecting the resolved policy limits.
    pub fn apply_to_model(&self, model: &Model) -> Model {
        let mut m = model.clone();
        if let Some(cap) = self.max_output_tokens {
            m.max_output_tokens = Some(i64::from(cap));
        }
        if let Some(cw) = self.context_window {
            m.context_length = Some(cw);
        }
        m
    }

    /// Produce an effectively normalized `OpenAIRequest` reflecting the resolved policy.
    ///
    /// Invariant:
    /// - If the client explicitly provided `max_tokens` or `max_completion_tokens`, it is PRESERVED.
    /// - If the client omitted both, `policy.max_output_tokens` is populated into `max_tokens`.
    /// - If `thinking_effort` is configured, it is an OVERRIDE, not a default: it REPLACES any
    ///   client-provided effort (`reasoning_effort`, `reasoningEffort`, `thinking_effort`, or the
    ///   `reasoning` object). A combo chain that passes the client's effort through a parent
    ///   (passthrough) must still be able to pin a final value at the leaf target.
    ///
    /// Computes lightweight scalar overrides without cloning `OpenAIRequest`
    /// (messages, tools, extra). Formatters that support borrowed views apply
    /// these directly during serialization.
    pub(crate) fn request_overrides(&self, req: &OpenAIRequest) -> PolicyRequestOverrides<'_> {
        let client_has_max = req.max_tokens.is_some()
            || req.extra.contains_key("max_completion_tokens")
            || req.extra.contains_key("max_tokens");
        let max_tokens = (!client_has_max)
            .then_some(self.max_output_tokens)
            .flatten();
        PolicyRequestOverrides {
            max_tokens,
            thinking_effort: self.thinking_effort.as_deref(),
        }
    }

    pub fn normalize_request(&self, req: &Arc<OpenAIRequest>) -> Arc<OpenAIRequest> {
        let client_has_max = req.max_tokens.is_some()
            || req.extra.contains_key("max_completion_tokens")
            || req.extra.contains_key("max_tokens");

        // Target-level thinking_effort always wins over client-supplied effort.
        // Gating on `!req.extra.contains_key(...)` here made every override dead
        // whenever the client pinned an effort that a passthrough parent combo
        // forwarded verbatim (client "medium" silently beat target "high").
        let needs_effort = self.thinking_effort.is_some();

        let needs_max = !client_has_max && self.max_output_tokens.is_some();

        if !needs_effort && !needs_max {
            return Arc::clone(req);
        }

        let mut patched = (**req).clone();
        if needs_max {
            patched.max_tokens = self.max_output_tokens;
        }
        if let Some(ref effort) = self.thinking_effort {
            patched
                .extra
                .insert("reasoning_effort".to_string(), serde_json::json!(effort));
            // Strip the client's competing effort variants so no dialect fallback
            // (anthropic `thinking_effort`, `reasoningEffort`, `reasoning.effort`)
            // can resurrect the overridden value downstream.
            patched.extra.remove("thinking_effort");
            patched.extra.remove("reasoningEffort");
            patched.extra.remove("reasoning");
        }

        Arc::new(patched)
    }
}

/// Borrowed scalar overrides produced by [`EffectiveTargetPolicy::request_overrides`]
/// so hot-path formatters never deep-clone `OpenAIRequest` + `messages` + `tools`.
#[derive(Debug, Clone, Copy, Default)]
pub struct PolicyRequestOverrides<'a> {
    pub(crate) max_tokens: Option<u32>,
    pub(crate) thinking_effort: Option<&'a str>,
}

impl PolicyRequestOverrides<'_> {
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.max_tokens.is_none() && self.thinking_effort.is_none()
    }
}

#[cfg(test)]
#[path = "../tests/unit/policy.rs"]
mod tests;
