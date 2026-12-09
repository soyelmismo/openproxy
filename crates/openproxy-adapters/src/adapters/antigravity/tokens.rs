pub const LOAD_CODE_ASSIST_URL: &str =
    "https://daily-cloudcode-pa.googleapis.com/v1internal:loadCodeAssist";
pub const ONBOARD_USER_URL: &str =
    "https://daily-cloudcode-pa.googleapis.com/v1internal:onboardUser";

/// `countTokens` upstream proxy URL.
pub const COUNT_TOKENS_URL: &str =
    "https://daily-cloudcode-pa.googleapis.com/v1internal:countTokens";

/// Parse the `:countTokens` response body and extract `totalTokens`.
pub fn parse_total_tokens(body: &serde_json::Value) -> Option<i64> {
    body.get("response")
        .and_then(|r| r.get("totalTokens"))
        .or_else(|| body.get("totalTokens"))
        .and_then(|v| v.as_i64())
}

/// Call `v1internal:countTokens` upstream and return the exact token count.
pub async fn count_tokens(
    upstream: &std::sync::Arc<crate::upstream::UpstreamClient>,
    access_token: &str,
    body: &serde_json::Value,
) -> std::result::Result<i64, String> {
    count_tokens_with_zdr(upstream, access_token, body, false).await
}

/// Call `v1internal:countTokens` upstream and return the exact token count.
///
/// When `zdr` is `true`, intermediate request/response JSON trees and byte
/// buffers are zeroized on drop across every exit path (success, error, or
/// cancellation), and raw upstream error bodies are never echoed in `Err`.
pub async fn count_tokens_with_zdr(
    upstream: &std::sync::Arc<crate::upstream::UpstreamClient>,
    access_token: &str,
    body: &serde_json::Value,
    zdr: bool,
) -> std::result::Result<i64, String> {
    struct ZdrJsonGuard {
        value: serde_json::Value,
        zdr: bool,
    }

    impl Drop for ZdrJsonGuard {
        fn drop(&mut self) {
            if self.zdr {
                openproxy_types::zdr::zeroize_json_value(&mut self.value);
            }
        }
    }

    struct ZdrVecGuard {
        buf: Vec<u8>,
        zdr: bool,
    }

    impl Drop for ZdrVecGuard {
        fn drop(&mut self) {
            if self.zdr {
                openproxy_types::zdr::zeroize_vec_u8(&mut self.buf);
            }
        }
    }

    struct ZdrBytesGuard {
        buf: bytes::Bytes,
        zdr: bool,
    }

    impl Drop for ZdrBytesGuard {
        fn drop(&mut self) {
            if self.zdr {
                openproxy_types::zdr::zeroize_bytes_if_unique(&mut self.buf);
            }
        }
    }

    let wrapped = ZdrJsonGuard {
        value: serde_json::json!({ "request": body }),
        zdr,
    };
    let mut serialized = ZdrVecGuard {
        buf: serde_json::to_vec(&wrapped.value).map_err(|e| {
            if zdr {
                format!("{COUNT_TOKENS_URL}: zdr:serialize_error")
            } else {
                format!("{COUNT_TOKENS_URL} serialize: {e}")
            }
        })?,
        zdr,
    };
    drop(wrapped);

    let mut req =
        crate::upstream::UpstreamRequest::post_json(COUNT_TOKENS_URL, bytes::Bytes::new());
    crate::antigravity_headers::insert_bearer(&mut req, access_token).map_err(|e| {
        if zdr {
            format!("{COUNT_TOKENS_URL}: zdr:auth_header_error")
        } else {
            format!("{COUNT_TOKENS_URL} build bearer header: {e}")
        }
    })?;
    crate::antigravity_headers::inject_antigravity_headers(&mut req.headers, None);
    req.is_streaming = false;
    req.body = Some(bytes::Bytes::from(std::mem::take(&mut serialized.buf)));
    drop(serialized);

    let cancel = crate::upstream::CancellationToken::new();
    let resp = upstream
        .call(req, crate::upstream::TimeoutProfile::Chat, cancel)
        .await
        .map_err(|e| {
            if zdr {
                format!("{COUNT_TOKENS_URL}: zdr:upstream_call_failed")
            } else {
                format!("{COUNT_TOKENS_URL} call: {e}")
            }
        })?;

    if !resp.status.is_success() {
        let status = resp.status.as_u16();
        if zdr {
            return Err(format!("{COUNT_TOKENS_URL}: zdr:upstream_http_{status}"));
        }
        let body_str =
            String::from_utf8_lossy(&resp.collect().await.unwrap_or_default()).into_owned();
        return Err(format!("{COUNT_TOKENS_URL} status {status}: {body_str}"));
    }

    let body_bytes = ZdrBytesGuard {
        buf: resp.collect_zdr(zdr).await.map_err(|e| {
            if zdr {
                format!("{COUNT_TOKENS_URL}: zdr:upstream_collect_failed")
            } else {
                format!("{COUNT_TOKENS_URL} collect: {e}")
            }
        })?,
        zdr,
    };
    let value = ZdrJsonGuard {
        value: serde_json::from_slice(&body_bytes.buf).map_err(|e| {
            if zdr {
                format!("{COUNT_TOKENS_URL}: zdr:parse_error")
            } else {
                format!("{COUNT_TOKENS_URL} parse: {e}")
            }
        })?,
        zdr,
    };
    parse_total_tokens(&value.value)
        .ok_or_else(|| format!("{COUNT_TOKENS_URL}: missing totalTokens"))
}

/// Call `loadCodeAssist` and extract `projectId` (or `None` when
/// the user is not yet on-boarded).
pub async fn load_code_assist(
    upstream: &std::sync::Arc<crate::upstream::UpstreamClient>,
    access_token: &str,
    metadata: &serde_json::Value,
) -> std::result::Result<Option<String>, String> {
    let body = serde_json::json!({ "metadata": metadata });
    let body_bytes = crate::antigravity_headers::oauth_post_json(
        upstream,
        LOAD_CODE_ASSIST_URL,
        &body,
        access_token,
        crate::upstream::TimeoutProfile::OAuth,
    )
    .await?;
    let value: serde_json::Value = serde_json::from_slice(&body_bytes)
        .map_err(|e| format!("{LOAD_CODE_ASSIST_URL} parse: {e}"))?;
    Ok(value
        .get("cloudaicompanionProject")
        .and_then(|v| v.as_str())
        .map(std::string::ToString::to_string)
        .or_else(|| {
            value
                .get("cloudaicompanionProject")
                .and_then(|v| v.get("id"))
                .and_then(|v| v.as_str())
                .map(std::string::ToString::to_string)
        }))
}

/// Call `onboardUser` and return `Ok(Some(project_id))` on success,
/// or `Ok(None)` when the server has not finished onboarding yet.
pub async fn onboard_user(
    upstream: &std::sync::Arc<crate::upstream::UpstreamClient>,
    access_token: &str,
    project_id: &str,
    metadata: &serde_json::Value,
) -> std::result::Result<Option<String>, String> {
    let body = serde_json::json!({
        "projectId": project_id,
        "metadata": metadata,
        "tier": "free-tier",
    });
    let body_bytes = crate::antigravity_headers::oauth_post_json(
        upstream,
        ONBOARD_USER_URL,
        &body,
        access_token,
        crate::upstream::TimeoutProfile::OAuth,
    )
    .await?;
    let value: serde_json::Value = serde_json::from_slice(&body_bytes)
        .map_err(|e| format!("{ONBOARD_USER_URL} parse: {e}"))?;
    Ok(value
        .get("cloudaicompanionProject")
        .and_then(|v| v.get("id"))
        .and_then(|v| v.as_str())
        .or_else(|| value.get("projectId").and_then(|v| v.as_str()))
        .map(std::string::ToString::to_string))
}

pub use crate::adapters::thought_signature_cache::{SENTINEL_SIGNATURE, is_real_signature};

/// Models that require thinking / thought signatures on Google Cloud Code (Antigravity).
/// Aligned 1:1 with Antigravity-Manager `model_forces_server_thinking`.
pub(crate) fn should_inject_thought_signatures(model: &str) -> bool {
    let m = model.to_ascii_lowercase();
    if m.is_empty()
        || m.contains("image")
        || m.contains("imagen")
        || m.contains("embed")
        || m.contains("lite")
        || m.contains("claude")
    {
        return false;
    }
    m.contains("gemini")
        || m.contains("flash")
        || m.contains("pro")
        || m.contains("agent")
        || m.contains("thinking")
        || m.contains("o1")
        || m.contains("o3")
        || m.contains("deepseek")
}

#[cfg(test)]
pub(crate) fn inject_sentinel_thought_signatures(contents: &mut serde_json::Value, model: &str) {
    inject_sentinel_thought_signatures_scoped(contents, model, "");
}

pub(crate) fn inject_sentinel_thought_signatures_scoped(
    contents: &mut serde_json::Value,
    model: &str,
    scope: &str,
) {
    let is_thinking_enabled = should_inject_thought_signatures(model);
    let is_claude = model.to_ascii_lowercase().contains("claude");
    let Some(arr) = contents.as_array_mut() else {
        return;
    };

    for msg in arr {
        let role = msg.get("role").and_then(|r| r.as_str()).unwrap_or("");
        let is_model = role == "model" || role == "assistant";

        let Some(parts) = msg.get_mut("parts").and_then(|p| p.as_array_mut()) else {
            continue;
        };

        if is_claude {
            // Cloud Code's Claude bridge maps `thought: true` parts into
            // Anthropic thinking blocks, which are rejected with
            // `thinking.signature: Field required` when no valid signature
            // rides on the turn. Placeholder reasoning is dropped, unsigned
            // reasoning is downgraded to plain text, and a real signature is
            // moved to the turn's anchor part (first non-thought part),
            // matching the official client wire format.
            sanitize_claude_thinking_parts(parts, is_model);
            continue;
        }

        if !is_thinking_enabled {
            let mut cleaned_parts = Vec::with_capacity(parts.len());
            for mut part in parts.drain(..) {
                if let Some(obj) = part.as_object_mut() {
                    obj.remove("thought_signature");
                    obj.remove("thoughtSignature");
                }
                let is_thought = part
                    .get("thought")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
                    || (part.get("thoughtSignature").is_some()
                        && part.get("functionCall").is_none()
                        && part.get("functionResponse").is_none());
                if is_thought {
                    let text = part
                        .get("text")
                        .and_then(|t| t.as_str())
                        .unwrap_or("")
                        .trim();
                    if !text.is_empty() && text != "..." && text != "·" {
                        cleaned_parts.push(serde_json::json!({ "text": text }));
                    }
                } else {
                    cleaned_parts.push(part);
                }
            }
            *parts = cleaned_parts;
            continue;
        }

        // Clean snake_case thought_signature and normalize to camelCase thoughtSignature
        for part in parts.iter_mut() {
            if let Some(obj) = part.as_object_mut()
                && let Some(sig) = obj.remove("thought_signature")
                && !obj.contains_key("thoughtSignature")
            {
                obj.insert("thoughtSignature".to_string(), sig);
            }
        }

        if !is_model {
            continue;
        }

        let mut thinking_parts = Vec::new();
        let mut other_parts = Vec::new();

        for part in parts.drain(..) {
            let is_thought = part
                .get("thought")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
                || (part.get("thoughtSignature").is_some()
                    && part.get("functionCall").is_none()
                    && part.get("functionResponse").is_none());
            if is_thought {
                thinking_parts.push(part);
            } else {
                other_parts.push(part);
            }
        }

        // Re-inject cached real thoughtSignature onto functionCall parts BEFORE
        // computing turn_real_sig so synthetic or unsigned thinking parts also
        // inherit the cached real signature instead of SENTINEL_SIGNATURE.
        crate::adapters::thought_signature_cache::backfill_function_call_thought_signatures(
            &mut other_parts,
            true,
            scope,
        );

        let turn_real_sig = other_parts.iter().find_map(|p| {
            if p.get("functionCall").is_some() || p.get("function_call").is_some() {
                p.get("thoughtSignature")
                    .and_then(|s| s.as_str())
                    .filter(|s| is_real_signature(s))
                    .map(str::to_string)
            } else {
                None
            }
        });

        if thinking_parts.is_empty() {
            let has_fc = other_parts
                .iter()
                .any(|p| p.get("functionCall").is_some() || p.get("function_call").is_some());
            if has_fc {
                let sig = turn_real_sig.as_deref().unwrap_or(SENTINEL_SIGNATURE);
                thinking_parts.push(serde_json::json!({
                    "text": "...",
                    "thought": true,
                    "thoughtSignature": sig,
                }));
            }
        } else if let Some(ref real_sig) = turn_real_sig {
            for tp in &mut thinking_parts {
                let valid = tp
                    .get("thoughtSignature")
                    .and_then(|s| s.as_str())
                    .is_some_and(is_real_signature);
                if !valid {
                    tp["thoughtSignature"] = serde_json::json!(real_sig);
                }
            }
        } else {
            for tp in &mut thinking_parts {
                if tp.get("thoughtSignature").is_none() {
                    tp["thoughtSignature"] = serde_json::json!(SENTINEL_SIGNATURE);
                }
            }
        }

        parts.extend(thinking_parts);
        parts.extend(other_parts);
    }
}

/// True when a thought text carries no information (empty, dots, middots).
fn is_placeholder_thought_text(text: &str) -> bool {
    let t = text.trim();
    t.is_empty() || t.chars().all(|c| matches!(c, '.' | '·' | '…'))
}

/// Repairs Claude thought parts for the Cloud Code bridge.
///
/// The bridge converts every `thought: true` part into an Anthropic thinking
/// block whose `signature` field is required, so a thought part may only stay
/// flagged when the turn carries a real signature. Following the official
/// client wire format, the signature rides on the turn's anchor part (the
/// first non-thought part), never on the thought part itself.
fn sanitize_claude_thinking_parts(parts: &mut Vec<serde_json::Value>, is_model: bool) {
    // Harvest the turn's real signature and strip signature fields from every
    // part. The Gemini sentinel is not a valid Claude signature and is
    // discarded by `is_real_signature`.
    let mut real_sig: Option<String> = None;
    for part in parts.iter_mut() {
        let Some(obj) = part.as_object_mut() else {
            continue;
        };
        let raw_sig = obj
            .get("thoughtSignature")
            .or_else(|| obj.get("thought_signature"))
            .and_then(|s| s.as_str())
            .filter(|s| is_real_signature(s))
            .map(str::to_string);
        obj.remove("thoughtSignature");
        obj.remove("thought_signature");
        if let Some(sig) = raw_sig
            && real_sig.is_none()
        {
            real_sig = Some(sig);
        }
    }

    let mut cleaned: Vec<serde_json::Value> = Vec::with_capacity(parts.len());
    for mut part in parts.drain(..) {
        let is_thought = part
            .get("thought")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if !is_thought {
            cleaned.push(part);
            continue;
        }

        let text = part
            .get("text")
            .and_then(|t| t.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if is_placeholder_thought_text(&text) {
            continue;
        }

        if real_sig.is_some() {
            // Replayable thinking: keep the flag, the signature lands on the
            // anchor part below.
            cleaned.push(part);
        } else if let Some(obj) = part.as_object_mut() {
            // Unsigned reasoning must not reach the bridge as thinking;
            // downgrade it to visible text to preserve the context.
            obj.remove("thought");
            obj.insert("text".to_string(), serde_json::Value::String(text));
            cleaned.push(part);
        }
    }

    if let (Some(sig), true) = (&real_sig, is_model)
        && let Some(anchor) = cleaned.iter_mut().find(|p| {
            p.get("thought").and_then(|v| v.as_bool()) != Some(true)
                && p.get("functionResponse").is_none()
        })
        && let Some(obj) = anchor.as_object_mut()
    {
        obj.insert(
            "thoughtSignature".to_string(),
            serde_json::Value::String(sig.clone()),
        );
    }

    if cleaned.is_empty() {
        cleaned.push(serde_json::json!({ "text": "..." }));
    }
    *parts = cleaned;
}
