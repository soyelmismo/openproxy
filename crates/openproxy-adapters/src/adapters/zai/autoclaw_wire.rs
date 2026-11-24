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

fn identity_headers() -> [(&'static str, String); 8] {
    let now = openproxy_types::now_unix_secs_str();
    let sign = super::md5::md5_hex(format!("{APP_ID}&{now}&{APP_KEY}"));
    [
        ("X-Version", VERSION.into()),
        ("X-Tm", "linux".into()),
        ("X-Product", "autoclaw".into()),
        ("X-Auth-Appid", APP_ID.into()),
        ("X-Auth-TimeStamp", now),
        ("X-Auth-Sign", sign),
        ("X-Lang", "en".into()),
        ("X-Channel", "official".into()),
    ]
}

fn bearer(token: &str) -> String {
    let token = token.trim();
    if token
        .get(..7)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("Bearer "))
    {
        token.to_owned()
    } else {
        crate::upstream::format_bearer(token)
    }
}

#[cfg(feature = "upstream-hyper")]
pub(super) fn set_catalog_headers(req: &mut UpstreamRequest, token: &str) -> Result<()> {
    for (name, value) in identity_headers()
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
    let managed: Vec<_> = identity_headers()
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
        if format == TargetFormat::Openai
            && let Some(max_tokens) = obj.remove("max_tokens")
        {
            obj.entry("max_completion_tokens").or_insert(max_tokens);
        }
    })
}
