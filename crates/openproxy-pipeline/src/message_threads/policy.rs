//! Shared routing policy. A client profile is not proof of upstream support.
use super::*;
use crate::PipelineRequest;
use openproxy_types::{TargetFormat, combos::ComboTarget, models::Model};
use std::sync::OnceLock;

fn selected(routes: &str, provider: &str, model: &str) -> bool {
    provider == "claude-code"
        || routes.split(',').map(str::trim).any(|route| {
            route
                .split_once(':')
                .is_some_and(|(p, m)| !p.is_empty() && !m.is_empty() && p == provider && m == model)
        })
}

pub(crate) fn route_key(
    req: &PipelineRequest,
    target: &ComboTarget,
    model: &Model,
    format: TargetFormat,
) -> Option<MessageThreadKey> {
    static OPT_IN: OnceLock<String> = OnceLock::new();
    let provider = target.provider_id.as_str();
    let r = &req.openai_request;
    if format != TargetFormat::Anthropic
        || req.zdr
        || req.active_system_prefix.is_some()
        || r.extra.contains_key("thread")
        || req.compressed_messages.get().is_some_and(Option::is_some)
        || !selected(
            OPT_IN.get_or_init(|| std::env::var("OPENPROXY_MESSAGE_THREADS").unwrap_or_default()),
            provider,
            model.model_id.as_str(),
        )
    {
        return None;
    }
    // If a provider removes the thread field, never send a delta without its anchor.
    let adapter = req
        .pinned_adapters
        .lock()
        .get(&target.provider_id)
        .cloned()?;
    if adapter.config().extra_headers.iter().any(|(name, value)| {
        (name.eq_ignore_ascii_case("x-openproxy-strip-params")
            || name.eq_ignore_ascii_case("x-strip-params"))
            && value.split(',').any(|param| param.trim() == "thread")
    }) {
        return None;
    }
    let canonical =
        crate::stages::target_headers::session::resolve_canonical_session(&req.request_headers, r);
    let mut key = MessageThreadKey::new(req.api_key_id?, target.account_id, canonical);
    let mut h = DefaultHasher::new();
    key.session_hash.hash(&mut h);
    adapter.config().base_url.hash(&mut h);
    (
        provider,
        target.id,
        target.combo_id,
        target.model_row_id,
        model.model_id.as_str(),
        target.client_profile.or(model.client_profile),
        &target.thinking_effort,
    )
        .hash(&mut h);
    // Inherited settings must not silently change between create and continue.
    (
        &r.model,
        &r.tools,
        &r.tool_choice,
        &r.stop,
        &r.user,
        r.temperature.map(f32::to_bits),
        r.top_p.map(f32::to_bits),
        r.top_k,
    )
        .hash(&mut h);
    for (name, value) in &r.extra {
        name.hash(&mut h);
        value.hash(&mut h);
    }
    key.session_hash = h.finish();
    Some(key)
}

pub(crate) fn apply_plan(
    obj: &mut serde_json::Map<String, serde_json::Value>,
    plan: &serde_json::Value,
) {
    if plan["type"] == "continue" {
        obj.retain(|name, _| {
            matches!(
                name.as_str(),
                "model" | "max_tokens" | "messages" | "metadata" | "thinking" | "stream"
            )
        });
        if let Some(meta) = obj.get_mut("metadata").and_then(|m| m.as_object_mut()) {
            meta.retain(|k, _| k == "user_id" || k == "session_id");
        }
    }
    obj.insert("thread".to_owned(), plan.clone());
}

#[cfg(test)]
#[path = "../../tests/unit/message_threads__policy.rs"]
mod tests;
