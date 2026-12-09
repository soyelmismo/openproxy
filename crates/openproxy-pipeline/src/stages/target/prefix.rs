//! System-prefix resolution for dispatch: reads the active target system
//! prefixes (inheritance from parent sub-combo targets, the System One
//! decision router). Split from `target.rs` to keep each stage file under
//! the LOC invariant.

use crate::context::PipelineContext;
use openproxy_types::OpenAIMessage;
use openproxy_types::combos::ComboTargetSystemPrefix;
use rusqlite::Connection;
use serde_json::{Value, json};
use std::borrow::Cow;
use std::sync::{Arc, LazyLock, Weak};
use std::time::{Duration, Instant};

const PREFIX_CACHE_TTL: Duration = Duration::from_secs(5);

type PrefixCacheEntry = (
    Weak<parking_lot::Mutex<Connection>>,
    Instant,
    Arc<[ComboTargetSystemPrefix]>,
);

static SYSTEM_PREFIX_CACHE: LazyLock<dashmap::DashMap<(usize, i64), PrefixCacheEntry>> =
    LazyLock::new(|| dashmap::DashMap::with_shard_amount(16));

async fn cached_active_target_system_prefixes(
    ctx: &PipelineContext,
    target_id: openproxy_types::ids::ComboTargetId,
) -> Option<Arc<[ComboTargetSystemPrefix]>> {
    let conn = &ctx.pipeline.conn;
    let key = (Arc::as_ptr(conn) as usize, target_id.0);
    let now = Instant::now();

    if let Some(entry) = SYSTEM_PREFIX_CACHE.get(&key) {
        let (weak, loaded_at, prefixes) = entry.value();
        if weak.upgrade().is_some_and(|live| Arc::ptr_eq(&live, conn))
            && now.saturating_duration_since(*loaded_at) < PREFIX_CACHE_TTL
        {
            return Some(Arc::clone(prefixes));
        }
    }

    let fetched = ctx
        .pipeline
        .read_db(move |c| openproxy_db::combos::list_active_target_system_prefixes(c, target_id))
        .await
        .ok()?;
    let shared: Arc<[ComboTargetSystemPrefix]> = Arc::from(fetched);

    if SYSTEM_PREFIX_CACHE.len() >= 128 {
        SYSTEM_PREFIX_CACHE.retain(|_, (weak, loaded_at, _)| {
            weak.strong_count() > 0 && now.saturating_duration_since(*loaded_at) < PREFIX_CACHE_TTL
        });
        if SYSTEM_PREFIX_CACHE.capacity() > SYSTEM_PREFIX_CACHE.len().saturating_mul(4) {
            SYSTEM_PREFIX_CACHE.shrink_to_fit();
        }
    }
    SYSTEM_PREFIX_CACHE.insert(key, (Arc::downgrade(conn), now, Arc::clone(&shared)));
    Some(shared)
}
/// Resolves which system prefix to inject for the chosen target.
/// - Checks `target_id` first; if empty and `inherited_parent_id` is present, checks the parent target.
/// - 0 active prefixes: returns None (no prefix injected).
/// - 1 active prefix: returns Some(system_text) directly.
/// - Two or more active prefixes: runs System One decision router (Laya/Jev) evaluating
///   each prefix's `criteria` against the user's prompt to select the best persona.
pub(super) async fn resolve_system_prefix_for_target(
    ctx: &PipelineContext,
    target_id: openproxy_types::ids::ComboTargetId,
    inherited_parent_id: Option<openproxy_types::ids::ComboTargetId>,
) -> Option<String> {
    let mut prefixes = cached_active_target_system_prefixes(ctx, target_id).await?;

    let effective_target_id = if prefixes.is_empty()
        && let Some(parent_id) = inherited_parent_id
    {
        let parent_prefixes = cached_active_target_system_prefixes(ctx, parent_id).await?;
        if !parent_prefixes.is_empty() {
            tracing::debug!(
                target_id = target_id.0,
                parent_target_id = parent_id.0,
                count = parent_prefixes.len(),
                "inheriting system prefixes from parent sub-combo target"
            );
            prefixes = parent_prefixes;
            parent_id
        } else {
            target_id
        }
    } else {
        target_id
    };

    if prefixes.is_empty() {
        return None;
    }

    if prefixes.len() == 1 {
        tracing::debug!(
            target_id = effective_target_id.0,
            prefix_name = %prefixes[0].name,
            "single active system prefix; injecting directly"
        );
        return Some(prefixes[0].system_text.clone());
    }

    // >= 2 active prefixes: evaluate semantic criteria with System One decision model
    let combo = ctx.combo.as_ref()?;
    let raw_state = crate::stages::decision::extract_prompt_state(
        &ctx.req.openai_request,
        crate::stages::decision::MAX_PROMPT_CHARS,
    );
    let state_text = crate::stages::decision::redact_state_text_if_pii(ctx, raw_state);
    let candidates: Vec<(String, String)> = prefixes
        .iter()
        .map(|p| (p.id.to_string(), p.criteria.clone()))
        .collect();

    match crate::stages::decision::query_system_one_choice(
        ctx,
        combo,
        state_text,
        "prefix_selection",
        "Select the most appropriate persona/system prefix ID to handle this user query according to domain, tone, and requirements.".to_string(),
        candidates,
    )
    .await
    {
        Ok(Some(answer)) => {
            if let Some(ref choice_str) = answer.choice
                && let Ok(chosen_id) = choice_str.parse::<i64>()
                && let Some(found) = prefixes.iter().find(|p| p.id == chosen_id)
            {
                tracing::info!(
                    target_id = target_id.0,
                    chosen_prefix_id = chosen_id,
                    chosen_prefix_name = %found.name,
                    "semantic system prefix router selected persona"
                );
                return Some(found.system_text.clone());
            }
            // Fallback: choose highest priority / first
            Some(prefixes[0].system_text.clone())
        }
        Ok(None) => {
            tracing::debug!(
                target_id = target_id.0,
                "system prefix decision router returned no answer; defaulting to first prefix"
            );
            Some(prefixes[0].system_text.clone())
        }
        Err(e) => {
            if ctx.req.zdr {
                let sanitized = openproxy_types::zdr::zdr_sanitized_error_summary(&e);
                tracing::warn!(
                    target_id = target_id.0,
                    error = %sanitized,
                    "system prefix decision router failed; defaulting to first prefix"
                );
            } else {
                tracing::warn!(
                    target_id = target_id.0,
                    error = %e,
                    "system prefix decision router failed; defaulting to first prefix"
                );
            }
            Some(prefixes[0].system_text.clone())
        }
    }
}

/// Add the configured context without rewriting the original request, which
/// is shared by all attempts. A separate system message is the fallback, not
/// a mutation of a user turn, tool result or assistant reply.
#[cfg(test)]
pub(super) fn with_system_prefix<'a>(
    messages: &'a [OpenAIMessage],
    prefix: Option<&str>,
) -> Cow<'a, [OpenAIMessage]> {
    with_system_prefix_zdr(messages, prefix, false)
}

pub(super) fn with_system_prefix_zdr<'a>(
    messages: &'a [OpenAIMessage],
    prefix: Option<&str>,
    zdr: bool,
) -> Cow<'a, [OpenAIMessage]> {
    let Some(prefix) = prefix else {
        return Cow::Borrowed(messages);
    };

    let mut messages = messages.to_vec();
    if let Some(message) = messages
        .first_mut()
        .filter(|m| matches!(m.role.as_str(), "system" | "developer"))
    {
        match &mut message.content {
            Some(Value::String(text)) => {
                let new_text = prepend_context(prefix, text);
                let mut old = std::mem::replace(text, new_text);
                if zdr {
                    openproxy_types::zdr::zeroize_string(&mut old);
                }
            }
            Some(Value::Array(parts)) => {
                if let Some(part) = parts.first_mut().filter(|part| {
                    matches!(
                        part.get("type").and_then(Value::as_str),
                        Some("text" | "input_text")
                    )
                }) && let Some(text) = part.get("text").and_then(Value::as_str)
                {
                    let new_text = prepend_context(prefix, text);
                    let mut old = std::mem::replace(&mut part["text"], Value::String(new_text));
                    if zdr {
                        openproxy_types::zdr::zeroize_json_value(&mut old);
                    }
                } else {
                    parts.insert(0, json!({"type": "text", "text": format!("{prefix}\n\n")}));
                }
            }
            content @ (None | Some(Value::Null)) => {
                *content = Some(Value::String(prefix.to_owned()));
            }
            _ => messages.insert(0, system_message(prefix)),
        }
    } else {
        messages.insert(0, system_message(prefix));
    }
    Cow::Owned(messages)
}

pub(crate) fn prepend_context(prefix: &str, text: &str) -> String {
    if text.is_empty() {
        prefix.to_owned()
    } else {
        format!("{prefix}\n\n{text}")
    }
}

fn system_message(text: &str) -> OpenAIMessage {
    OpenAIMessage {
        role: "system".into(),
        content: Some(Value::String(text.to_owned())),
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extra: Default::default(),
    }
}

pub(crate) fn prepare_messages_for_formatting(
    ctx: &PipelineContext,
) -> &[openproxy_types::OpenAIMessage] {
    let cloned_messages_ref = ctx.req.compressed_messages.get_or_init(|| {
        let pii_enabled = ctx.pipeline.config.pii_config.pii_enabled;
        let compression_needed = openproxy_compression::would_compress(
            &ctx.req.openai_request.messages,
            ctx.pipeline.config.compression_mode,
        );
        // Canonicalise media unconditionally. Every target formatter reads one
        // vocabulary, so a part that keeps the dialect it arrived in (an
        // `input_image` from a Responses client, an Anthropic `document`) is
        // dropped by whichever formatter does not know that spelling. Doing it
        // here — before the formatter is even selected — is what makes the
        // translation matrix work for every client/target pair instead of only
        // for the OpenAI target, whose formatter happens to normalise.
        let media_needs_canonicalisation = ctx.req.openai_request.messages.iter().any(|m| {
            let Some(serde_json::Value::Array(parts)) = &m.content else {
                return false;
            };
            parts
                .iter()
                .any(|part| part.get("type").and_then(Value::as_str) != Some("text"))
        });

        if !pii_enabled && !compression_needed && !media_needs_canonicalisation {
            *ctx.req.compression_stats.lock() =
                Some(openproxy_compression::stats::CompressionStats::empty());
            return None;
        }

        let mut msgs = ctx.req.openai_request.messages.clone();

        if media_needs_canonicalisation {
            for msg in &mut msgs {
                if let Some(serde_json::Value::Array(parts)) = &msg.content {
                    let canonical = crate::formatting::media::canonical_media_parts(parts);
                    let new_content = Some(if canonical.is_empty() {
                        serde_json::Value::String(msg.extract_text())
                    } else {
                        serde_json::Value::Array(canonical)
                    });
                    let old_content = std::mem::replace(&mut msg.content, new_content);
                    if ctx.req.zdr
                        && let Some(mut old) = old_content
                    {
                        openproxy_types::zdr::zeroize_json_value(&mut old);
                    }
                }
            }
        }

        if pii_enabled {
            let engine = crate::pii::PiiEngine::from_config(&ctx.pipeline.config.pii_config);
            let reversible = ctx.pipeline.config.pii_config.pii_reversible;
            let mut guard = ctx.req.pii_session.lock();
            let session = guard.get_or_insert_with(|| crate::pii::PiiSession::new(reversible));
            let redacted = engine.redact_messages(&msgs, session);
            drop(guard);
            if ctx.req.zdr {
                for msg in &mut msgs {
                    openproxy_types::zdr::zeroize_openai_message(msg);
                }
            }
            msgs = redacted;
        }

        if compression_needed {
            let stats = openproxy_compression::apply_compression(
                &mut msgs,
                ctx.pipeline.config.compression_mode,
            );
            *ctx.req.compression_stats.lock() = Some(stats);
        } else {
            *ctx.req.compression_stats.lock() =
                Some(openproxy_compression::stats::CompressionStats::empty());
        }

        Some(msgs)
    });

    cloned_messages_ref
        .as_deref()
        .unwrap_or(&ctx.req.openai_request.messages)
}
