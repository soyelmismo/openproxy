//! `FormattingStage`: final body/format adaptation for the chosen target
//! (target format, streaming flags, stream-body enforcement) and the shared
//! stream-policy helpers used by both the unary and streaming dispatchers.

use crate::context::PipelineContext;
use crate::stage::{PipelineNext, PipelineStage};
use crate::{FailureContext, PipelineResult};
use openproxy_types::{TargetFormat, error::CoreError};

use super::prefix::{
    prepare_messages_for_formatting, resolve_system_prefix_for_target, with_system_prefix_zdr,
};

#[derive(Clone, Copy)]
pub struct FormattingStage;

impl PipelineStage for FormattingStage {
    async fn execute(
        &self,
        ctx: &mut PipelineContext,
        next: PipelineNext<'_>,
    ) -> Result<PipelineResult, CoreError> {
        let current = ctx.current_target.as_ref().ok_or_else(|| {
            CoreError::Internal("missing current_target in pipeline context".into())
        })?;
        let Some(adapter) = crate::context::pinned_adapter(
            &ctx.req,
            &ctx.pipeline.config.adapters,
            &current.target.provider_id,
        ) else {
            let err = CoreError::ProviderNotFound(current.target.provider_id.to_string());
            return fail_stage!(ctx, &current.target, &err, None);
        };

        let zai_route = if current.target.provider_id.as_str() == "zai" {
            match Box::pin(crate::stages::zai::prepare_zai_route(
                &ctx.pipeline,
                current,
                &adapter.config().base_url,
                ctx.req.proxy_override.as_ref(),
            ))
            .await
            {
                Ok(route) => Some(route),
                Err(error) => {
                    return fail_stage!(ctx, &current.target, &error, Some(&current.model));
                }
            }
        } else {
            None
        };
        let target_format = zai_route.as_ref().map_or_else(
            || {
                openproxy_adapters::adapters::resolve_target_format(
                    adapter.format(),
                    current.model.target_format,
                )
            },
            |prepared| prepared.route.format,
        );
        let model_streaming = current.model.capabilities().and_then(|c| c.streaming);
        let adapter_streaming = adapter.forced_streaming();
        let stream = resolve_upstream_streaming(model_streaming, adapter_streaming);

        // Resolve and inject system prefix for this target if configured
        // (Supports inheritance: if this target was flattened from a parent sub-combo target,
        // it checks its own prefixes first; if empty, inherits the parent target's prefixes).
        let zdr = ctx.req.zdr;
        if zdr && let Some(ref mut prev_prefix) = ctx.req.active_system_prefix {
            openproxy_types::zdr::zeroize_string(prev_prefix);
        }
        ctx.req.active_system_prefix = if current.target.id.0 > 0 {
            resolve_system_prefix_for_target(
                ctx,
                current.target.id,
                current.target.inherited_target_id,
            )
            .await
            .filter(|prefix| !prefix.trim().is_empty())
        } else {
            None
        };

        // Responses has a dedicated instructions field. Its formatter applies
        // the prefix there once, not to both instructions and input.
        let message_prefix = if target_format == TargetFormat::Responses {
            None
        } else {
            ctx.req.active_system_prefix.as_deref()
        };
        let messages =
            with_system_prefix_zdr(prepare_messages_for_formatting(ctx), message_prefix, zdr);

        let policy = crate::policy::EffectiveTargetPolicy::resolve(
            ctx.combo.as_ref(),
            &current.target,
            &current.model,
        );
        let effective_model = policy.apply_to_model(&current.model);

        let policy_overrides = policy.request_overrides(&ctx.req.openai_request);
        let formatter = crate::formatting::get_formatter(target_format);
        let (effective_messages_ref, synthetic_thread_header) = if ctx.req.zdr {
            (messages.as_ref(), None)
        } else {
            crate::message_threads::resolve_synthetic_thread_plan(
                ctx,
                target_format,
                adapter.id().as_str(),
                &messages,
            )
        };

        let formatted = formatter.format_request_with_overrides(
            &ctx.req,
            &effective_model,
            effective_messages_ref,
            stream,
            &adapter,
            policy_overrides,
        );
        if ctx.req.zdr
            && let std::borrow::Cow::Owned(mut owned) = messages
        {
            for msg in &mut owned {
                openproxy_types::zdr::zeroize_openai_message(msg);
            }
        }
        let body_bytes = match formatted
            .and_then(|body| {
                if let Some(thread_obj) = synthetic_thread_header.as_ref() {
                    crate::zdr_guard::patch_json_request_body_zdr(body, zdr, |obj| {
                        obj.insert("thread".to_string(), thread_obj.clone());
                    })
                } else {
                    Ok(body)
                }
            })
            .and_then(|body| {
                adapter.wrap_request_body(body, target_format, &current.model.model_id, current)
            })
            .and_then(|body| {
                if let Some(profile) = current.client_profile()
                    && adapter.id().as_str() != "claude-code"
                {
                    crate::stages::profile_cloaking::wrap_profile_request_body(
                        body,
                        profile,
                        target_format,
                        current,
                    )
                } else {
                    Ok(body)
                }
            })
            .and_then(|body| {
                // Devin bodies are protobuf envelopes by this point — JSON
                // param stripping would fail the parse on binary input.
                if target_format == openproxy_types::TargetFormat::Devin {
                    return Ok(body);
                }
                crate::formatting::strip_provider_configured_params_from_body_zdr(
                    body,
                    &adapter.config().extra_headers,
                    zdr,
                )
            })
            .and_then(|body| enforce_stream_body_zdr(body, target_format, stream, zdr))
        {
            Ok(b) => crate::zdr_guard::ZdrBytesGuard::new(b, zdr),
            Err(e) => return fail_stage!(ctx, &current.target, &e, Some(&current.model)),
        };

        // A prepaid key must prove it can pay the *maximum* cost of this
        // candidate before any upstream is touched. This runs after the exact
        // formatted body exists (so its byte length is a real token bound) and
        // before the dispatch stage, for unary and streaming alike. Without a
        // combo in context the check is skipped here: `DispatchStage` requires
        // the combo and re-runs this check on the final bytes, so no dispatch
        // path can reach the upstream unbounded.
        if let Some(combo) = ctx.combo.as_ref()
            && let Err(error) = crate::credit_budget::check_prepaid_dispatch(
                &ctx.pipeline,
                &ctx.req,
                combo,
                &current.target,
                &current.model,
                body_bytes.len(),
            )
            .await
        {
            drop(body_bytes);
            return fail_stage!(ctx, &current.target, &error, Some(&current.model));
        }

        if zdr && let Some(ref mut prev_body) = ctx.body_bytes {
            let _ = openproxy_types::zdr::zeroize_bytes_if_unique(prev_body);
        }
        ctx.zai_route = zai_route;
        ctx.target_format = Some(target_format);
        ctx.body_bytes = Some(body_bytes.take());
        ctx.is_streaming = Some(stream);
        next.execute(ctx).await
    }
}

/// Unary at either scope is an explicit veto. Auto always streams upstream,
/// independently of the downstream response format requested by the client.
pub(super) fn resolve_upstream_streaming(model: Option<bool>, provider: Option<bool>) -> bool {
    model != Some(false) && provider != Some(false)
}

/// Provider wrappers and parameter stripping cannot silently override transport
/// policy. Apply it before request finalization/signing, in the native dialect.
#[cfg(test)]
pub(super) fn enforce_stream_body(
    body: bytes::Bytes,
    format: openproxy_types::TargetFormat,
    stream: bool,
) -> Result<bytes::Bytes, CoreError> {
    enforce_stream_body_zdr(body, format, stream, false)
}

pub(super) fn enforce_stream_body_zdr(
    body: bytes::Bytes,
    format: openproxy_types::TargetFormat,
    stream: bool,
    zdr: bool,
) -> Result<bytes::Bytes, CoreError> {
    use openproxy_types::TargetFormat;
    use serde_json::{Map, Value};

    if matches!(format, TargetFormat::Gemini | TargetFormat::Devin) {
        // Gemini selects streaming through the URL, not JSON. Devin's body is
        // a Connect-RPC protobuf envelope: JSON patching would corrupt it and
        // the RPC has no stream flag (the endpoint is always server-streaming).
        return Ok(body);
    }
    if stream_body_already_conforms(&body, format, stream) {
        return Ok(body);
    }
    crate::zdr_guard::patch_json_request_body_zdr(body, zdr, |obj| {
        if format == TargetFormat::CommandCodeGo {
            if let Some(params) = obj.get_mut("params").and_then(Value::as_object_mut) {
                params.insert("stream".into(), Value::Bool(stream));
            }
        } else {
            obj.insert("stream".into(), Value::Bool(stream));
            if !stream {
                if let Some(mut removed) = obj.remove("stream_options")
                    && zdr
                {
                    openproxy_types::zdr::zeroize_json_value(&mut removed);
                }
            } else if format == TargetFormat::Openai
                && obj.get("messages").is_some_and(Value::is_array)
            {
                // Chat Completions only. The proxy needs usage even when the
                // client requested unary or opted out of usage on its side.
                // Check the final wire shape: Kiro uses Openai internally
                // but its wrapper emits a native AWS request without messages.
                let mut options = match obj.remove("stream_options") {
                    Some(Value::Object(options)) => options,
                    Some(mut other) => {
                        if zdr {
                            openproxy_types::zdr::zeroize_json_value(&mut other);
                        }
                        Map::new()
                    }
                    None => Map::new(),
                };
                options.insert("include_usage".into(), Value::Bool(true));
                obj.insert("stream_options".into(), Value::Object(options));
            }
        }
    })
}

pub(super) fn stream_request_url(url: String, stream: bool) -> String {
    if stream || !url.contains(":streamGenerateContent") {
        return url;
    }
    // Both Gemini and Antigravity use the same RPC suffix. Unary must not
    // retain the SSE query parameter even when the adapter supplied the URL.
    let url = url.replace(":streamGenerateContent", ":generateContent");
    let Some((base, query)) = url.split_once('?') else {
        return url;
    };
    let query = query
        .split('&')
        .filter(|part| *part != "alt=sse")
        .collect::<Vec<_>>()
        .join("&");
    if query.is_empty() {
        base.to_owned()
    } else {
        format!("{base}?{query}")
    }
}

/// Zero-DOM single-pass root-object JSON scanner for [`enforce_stream_body`].
///
/// Inspects only top-level keys `"stream"`, `"stream_options"`, and `"messages"`
/// while tracking `{}`/`[]` nesting depth and string escape sequences, tolerating
/// standard JSON ASCII whitespace. Returns `false` on any malformed or ambiguous
/// input so the caller falls back safely to `patch_json_request_body`.
fn stream_body_already_conforms(
    body: &[u8],
    format: openproxy_types::TargetFormat,
    stream: bool,
) -> bool {
    use openproxy_types::TargetFormat;

    if format == TargetFormat::CommandCodeGo {
        return false;
    }

    let mut i = skip_json_ws(body, 0);
    if body.get(i) != Some(&b'{') {
        return false;
    }
    i += 1;

    let mut seen_stream: Option<bool> = None;
    let mut has_stream_options = false;
    let mut stream_options_include_usage = false;
    let mut has_messages_array = false;

    loop {
        i = skip_json_ws(body, i);
        if body.get(i) == Some(&b'}') {
            i += 1;
            break;
        }
        let Some((k_start, k_end, after_key)) = parse_json_string_span(body, i) else {
            return false;
        };
        let key = &body[k_start..k_end];
        if key.contains(&b'\\') {
            return false;
        }
        i = skip_json_ws(body, after_key);
        if body.get(i) != Some(&b':') {
            return false;
        }
        i = skip_json_ws(body, i + 1);
        let Some(v_end) = skip_json_value(body, i) else {
            return false;
        };

        match key {
            b"stream" => match &body[i..v_end] {
                b"true" => seen_stream = Some(true),
                b"false" => seen_stream = Some(false),
                _ => return false,
            },
            b"stream_options" => {
                has_stream_options = true;
                stream_options_include_usage =
                    stream_options_has_include_usage_true(&body[i..v_end]);
            }
            b"messages" => {
                has_messages_array = body.get(i) == Some(&b'[');
            }
            _ => {}
        }

        i = skip_json_ws(body, v_end);
        match body.get(i) {
            Some(&b',') => i += 1,
            Some(&b'}') => {
                i += 1;
                break;
            }
            _ => return false,
        }
    }

    if skip_json_ws(body, i) != body.len() {
        return false;
    }

    if seen_stream != Some(stream) {
        return false;
    }
    if !stream {
        return !has_stream_options;
    }
    if format == TargetFormat::Openai && has_messages_array {
        return has_stream_options && stream_options_include_usage;
    }
    true
}

#[inline]
fn skip_json_ws(bytes: &[u8], mut i: usize) -> usize {
    while let Some(&b) = bytes.get(i) {
        if matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
            i += 1;
        } else {
            break;
        }
    }
    i
}

/// Parses a JSON string literal starting at `start` (pointing at `"`).
/// Returns `(inner_start, inner_end, next_index_after_closing_quote)`.
fn parse_json_string_span(bytes: &[u8], start: usize) -> Option<(usize, usize, usize)> {
    if bytes.get(start) != Some(&b'"') {
        return None;
    }
    let mut i = start + 1;
    while let Some(&b) = bytes.get(i) {
        if b == b'\\' {
            i += 2;
            if i > bytes.len() {
                return None;
            }
            continue;
        }
        if b == b'"' {
            return Some((start + 1, i, i + 1));
        }
        i += 1;
    }
    None
}

/// Advances past one JSON value starting at `start` (after whitespace),
/// returning the exclusive end index of the value.
fn skip_json_value(bytes: &[u8], start: usize) -> Option<usize> {
    let first = *bytes.get(start)?;
    match first {
        b'"' => parse_json_string_span(bytes, start).map(|(_, _, next)| next),
        b'{' | b'[' => {
            let mut depth = 0usize;
            let mut i = start;
            while let Some(&b) = bytes.get(i) {
                match b {
                    b'"' => {
                        let (_, _, next) = parse_json_string_span(bytes, i)?;
                        i = next;
                        continue;
                    }
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth = depth.checked_sub(1)?;
                        if depth == 0 {
                            return Some(i + 1);
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
            None
        }
        _ => {
            let mut i = start;
            while let Some(&b) = bytes.get(i) {
                if matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b',' | b'}' | b']') {
                    break;
                }
                i += 1;
            }
            (i > start).then_some(i)
        }
    }
}

/// Checks that a `stream_options` JSON value is an object whose top-level
/// `"include_usage"` key is `true`.
fn stream_options_has_include_usage_true(obj_bytes: &[u8]) -> bool {
    let mut i = skip_json_ws(obj_bytes, 0);
    if obj_bytes.get(i) != Some(&b'{') {
        return false;
    }
    i += 1;
    let mut include_usage: Option<bool> = None;
    loop {
        i = skip_json_ws(obj_bytes, i);
        if obj_bytes.get(i) == Some(&b'}') {
            i += 1;
            break;
        }
        let Some((k_start, k_end, after_key)) = parse_json_string_span(obj_bytes, i) else {
            return false;
        };
        let key = &obj_bytes[k_start..k_end];
        if key.contains(&b'\\') {
            return false;
        }
        i = skip_json_ws(obj_bytes, after_key);
        if obj_bytes.get(i) != Some(&b':') {
            return false;
        }
        i = skip_json_ws(obj_bytes, i + 1);
        let Some(v_end) = skip_json_value(obj_bytes, i) else {
            return false;
        };
        if key == b"include_usage" {
            match &obj_bytes[i..v_end] {
                b"true" => include_usage = Some(true),
                b"false" => include_usage = Some(false),
                _ => return false,
            }
        }
        i = skip_json_ws(obj_bytes, v_end);
        match obj_bytes.get(i) {
            Some(&b',') => i += 1,
            Some(&b'}') => {
                i += 1;
                break;
            }
            _ => return false,
        }
    }
    skip_json_ws(obj_bytes, i) == obj_bytes.len() && include_usage == Some(true)
}
