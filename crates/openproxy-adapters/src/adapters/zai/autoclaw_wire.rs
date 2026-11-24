//! AutoClaw 4.0.0 managed gateway request contract.
use bytes::Bytes;
#[cfg(feature = "upstream-hyper")]
use http::{HeaderName, HeaderValue};
#[cfg(feature = "upstream-hyper")]
use openproxy_types::CoreError;
use openproxy_types::{Result, TargetFormat};

#[cfg(feature = "upstream-hyper")]
use crate::upstream::UpstreamRequest;

const VERSION: &str = "4.0.0";
const APP_ID: &str = "100003";
const APP_KEY: &str = "38d2391985e2369a5fb8227d8e6cd5e5";
const REQUIRED_SYSTEM_PREFIX: &str =
    "You are AutoClaw. Answer the user directly and concisely.";

fn identity_headers(platform: &str) -> [(&'static str, String); 8] {
    let now = openproxy_types::now_unix_secs_str();
    let sign = super::md5::md5_hex(format!("{APP_ID}&{now}&{APP_KEY}"));
    [
        ("X-Version", VERSION.into()),
        ("X-Tm", platform.into()),
        ("X-Product", "autoclaw".into()),
        ("X-Auth-Appid", APP_ID.into()),
        ("X-Auth-TimeStamp", now),
        ("X-Auth-Sign", sign),
        ("X-Lang", "en".into()),
        ("X-Channel", "official".into()),
    ]
}

fn bearer(token: &str) -> String {
    let mut token = token.trim();
    while let Some(rest) = token
        .get(..7)
        .filter(|prefix| prefix.eq_ignore_ascii_case("Bearer "))
        .map(|_| token[7..].trim_start())
    {
        token = rest;
    }
    crate::upstream::format_bearer(token)
}

#[cfg(feature = "upstream-hyper")]
pub(super) fn set_catalog_headers(req: &mut UpstreamRequest, token: &str) -> Result<()> {
    for (name, value) in identity_headers("linux")
        .into_iter()
        .chain([("Authorization", bearer(token))])
    {
        let name = HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| CoreError::Internal("Invalid AutoClaw header name".into()))?;
        let value = HeaderValue::from_str(&value)
            .map_err(|_| CoreError::Auth("Invalid AutoClaw catalog credential".into()))?;
        req.headers.insert(name, value);
    }
    Ok(())
}

fn extract_text(content: &serde_json::Value) -> String {
    match content {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Array(parts) => parts
            .iter()
            .filter_map(|p| p.get("text").and_then(serde_json::Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

fn normalize_openai_system_messages(obj: &mut serde_json::Map<String, serde_json::Value>) {
    let Some(messages) = obj
        .get_mut("messages")
        .and_then(serde_json::Value::as_array_mut)
    else {
        return;
    };
    let mut orig_sys_instructions = Vec::new();
    for msg in messages.iter() {
        let role = msg.get("role").and_then(serde_json::Value::as_str);
        if matches!(role, Some("system" | "developer"))
            && let Some(content) = msg.get("content")
        {
            let text = extract_text(content);
            let trimmed = text.trim();
            if !trimmed.is_empty()
                && trimmed != REQUIRED_SYSTEM_PREFIX
                && !trimmed.starts_with(REQUIRED_SYSTEM_PREFIX)
            {
                orig_sys_instructions.push(trimmed.to_owned());
            }
        }
    }
    messages.retain(|m| {
        !matches!(
            m.get("role").and_then(serde_json::Value::as_str),
            Some("system" | "developer")
        )
    });
    if !orig_sys_instructions.is_empty() {
        let sys_block = format!(
            "[System Instructions & Context:\n{}\n]",
            orig_sys_instructions.join("\n\n")
        );
        if let Some(first_user) = messages
            .iter_mut()
            .find(|m| m.get("role").and_then(serde_json::Value::as_str) == Some("user"))
        {
            match first_user.get_mut("content") {
                Some(serde_json::Value::String(orig_u)) => {
                    *orig_u = format!("{sys_block}\n\n{orig_u}");
                }
                Some(serde_json::Value::Array(parts)) => {
                    parts.insert(
                        0,
                        serde_json::json!({
                            "type": "text",
                            "text": format!("{sys_block}\n\n"),
                        }),
                    );
                }
                _ => {}
            }
        } else {
            messages.insert(
                0,
                serde_json::json!({
                    "role": "user",
                    "content": sys_block,
                }),
            );
        }
    }
    messages.insert(
        0,
        serde_json::json!({
            "role": "system",
            "content": REQUIRED_SYSTEM_PREFIX,
        }),
    );
}

/// Called only after explicit selection of the AutoClaw route. No JWT or
/// caller-supplied header is allowed to select an upstream protocol.
pub(super) fn finalize(
    body: Bytes,
    headers: &mut Vec<(String, String)>,
    format: TargetFormat,
    upstream_model: &str,
    credential: &str,
) -> Result<Bytes> {
    let request_id = uuid::Uuid::new_v4().to_string();
    // AutoClaw's inference WAF rejects X-Tm: linux with HTTP 403 {"message":"forbidden"}.
    let managed: Vec<_> = identity_headers("windows")
        .into_iter()
        .chain([
            ("X-Authorization", bearer(credential)),
            ("User-Agent", format!("AutoClaw/{VERSION}")),
            ("X-Trace-Id", request_id.clone()),
            ("X-Request-Id", request_id),
            ("X-Request-Model", upstream_model.to_owned()),
            ("X-Client-Type", "pc".into()),
            ("x_trace_id", "autoclaw-desktop".into()),
            ("X-Session-Id", uuid::Uuid::new_v4().to_string()),
        ])
        .collect();
    headers.retain(|(name, _)| {
        !["Authorization", "x-api-key"]
            .iter()
            .any(|h| name.eq_ignore_ascii_case(h))
            && (format == TargetFormat::Anthropic
                || !name.eq_ignore_ascii_case("anthropic-version"))
            && !managed.iter().any(|(h, _)| name.eq_ignore_ascii_case(h))
    });
    headers.extend(
        managed
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value)),
    );
    crate::adapters::traits::patch_json_request_body(body, |obj| {
        obj.insert(
            "model".into(),
            serde_json::Value::String(upstream_model.to_owned()),
        );
        if format == TargetFormat::Openai {
            if let Some(max_tokens) = obj.remove("max_tokens") {
                obj.entry("max_completion_tokens").or_insert(max_tokens);
            }
            normalize_openai_system_messages(obj);
        }
    })
}
