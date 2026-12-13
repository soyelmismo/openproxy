use super::{
    AdapterAuthType, AdapterFormat, Arc, CancellationToken, CoreError, DiscoveredModel, ModelId,
    ProviderAdapterConfig, ProviderId, Result, TargetFormat, TimeoutProfile, UpstreamClient,
    UpstreamRequest,
};
use openproxy_types::ResultExt;

pub mod models;
pub use models::{
    MINIMAX_UPSTREAM_CONFIG_RAW_URL, current_dynamic_minimax_models, fetch_minimax_models_pipeline,
    merge_minimax_models, minimax_builtin_models, parse_minimax_config_ts,
    reset_dynamic_minimax_models, set_dynamic_minimax_models, try_fetch_upstream_minimax_models,
};

pub use crate::spoofer::{
    MINIMAX_SPOOFING_HEADERS, MiniMaxSpoofer,
    current_minimax_anthropic_version as current_anthropic_version,
    current_minimax_ua as current_user_agent,
    reset_dynamic_minimax_overrides as reset_dynamic_overrides,
    set_dynamic_minimax_anthropic_version as set_dynamic_anthropic_version,
    set_dynamic_minimax_extra_header as set_dynamic_extra_header,
    set_dynamic_minimax_ua as set_dynamic_user_agent,
};

#[cfg(test)]
pub(crate) use crate::spoofer::MINIMAX_TEST_LOCK;

/// Preset static and dynamic client spoofer for MiniMax Coding.
pub fn apply_minimax_spoofing_headers(req: &mut UpstreamRequest) {
    use crate::spoofer::ClientSpoofer;
    MiniMaxSpoofer.apply_to_request(req);
}

/// Adapter for MiniMax's Anthropic-compatible coding endpoint.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct MiniMaxAdapter {
    pub(crate) config: ProviderAdapterConfig,
}

impl MiniMaxAdapter {
    pub fn new() -> Self {
        Self {
            config: ProviderAdapterConfig {
                id: ProviderId::new("minimax"),
                name: "MiniMax Coding".into(),
                anonymous_fallback: false,
                rate_limit_scope: "account".into(),
                allow_loopback: false,
                predictive_rate_limit_enabled: true,
                base_url: "https://agent.minimax.io".into(),
                auth_type: AdapterAuthType::OAuth,
                format: AdapterFormat::Anthropic,
                extra_headers: vec![],
            },
        }
    }
}

use crate::adapters::ProviderAdapter;
crate::adapters::derive_default_from_new!(MiniMaxAdapter);

/// MiniMax's Anthropic-compatible Messages endpoint ignores Anthropic's
/// `thinking.budget_tokens` (verified: it is silently dropped upstream). It
/// controls thinking depth with `output_config.effort` and requires
/// `thinking.type == "adaptive"` (M3.1-Flash always thinks; "disabled" → HTTP 400).
///
/// The generic Anthropic translator has already turned the combo target's
/// `thinking_effort` into `thinking.budget_tokens`; here we translate that into
/// MiniMax's native dialect. Called from [`MiniMaxAdapter::wrap_request_body`].
fn patch_minimax_thinking_object(
    obj: &mut serde_json::Map<String, serde_json::Value>,
    effort: Option<&str>,
) -> bool {
    // Only rewrite when the translator actually produced a thinking block;
    // otherwise leave the request untouched (MiniMax applies its own default).
    if !obj.contains_key("thinking") {
        return false;
    }
    obj.insert(
        "thinking".to_string(),
        serde_json::json!({"type": "adaptive"}),
    );
    if let Some(effort) = effort.filter(|e| *e != "none") {
        let output_cfg = obj
            .entry("output_config".to_string())
            .or_insert_with(|| serde_json::json!({}));
        if let Some(map) = output_cfg.as_object_mut() {
            map.insert("effort".to_string(), serde_json::json!(effort));
        } else {
            *output_cfg = serde_json::json!({"effort": effort});
        }
    }
    true
}

impl ProviderAdapter for MiniMaxAdapter {
    crate::adapters::impl_adapter_config!();

    fn models_dev_canonical_ids(&self) -> &'static [&'static str] {
        &["minimax"]
    }

    fn metadata(&self) -> openproxy_types::ProviderMetadata {
        let mut meta = openproxy_types::ProviderMetadata::custom_default();
        meta.built_in = true;
        meta.deletable = false;
        meta.supports_quota = true;
        meta.quota_refresh_supported = true;
        meta.requires_oauth = false;
        // MiniMax is Auth0-backed and rotates refresh tokens on each use.
        // Refresh 5 min early to avoid cascade revocation races.
        meta.oauth_refresh_lead_seconds = Some(300);
        meta
    }

    fn build_chat_url(&self, _target_format: TargetFormat, _model: &ModelId) -> String {
        let base = self.config.base_url.trim_end_matches('/');
        if base.contains("agent.minimax") {
            if base.ends_with("/messages") {
                base.to_string()
            } else if base.ends_with("/v1") {
                format!("{base}/messages")
            } else {
                format!("{base}/mavis/api/v1/llm/v1/messages")
            }
        } else if base.ends_with("/messages") {
            base.to_string()
        } else if base.ends_with("/anthropic/v1") {
            format!("{base}/messages?beta=true")
        } else {
            format!("{base}/anthropic/v1/messages?beta=true")
        }
    }

    fn build_headers(
        &self,
        api_key: &str,
        _target_format: TargetFormat,
        _model: &ModelId,
    ) -> Vec<(String, String)> {
        let trimmed = api_key.trim();
        let auth = if !trimmed.is_empty() {
            Some(crate::upstream::bearer_auth_header(trimmed))
        } else {
            None
        };
        let mut headers =
            super::build_spoofer_headers(auth, &MiniMaxSpoofer, &self.config.extra_headers);
        if trimmed.starts_with("sk-") {
            crate::spoofer::upsert_header(&mut headers, "x-api-key", trimmed);
        }
        headers
    }

    fn wrap_request_body(
        &self,
        body: bytes::Bytes,
        target_format: TargetFormat,
        _model: &ModelId,
        resolved_target: &openproxy_types::context::ResolvedTarget,
    ) -> std::result::Result<bytes::Bytes, openproxy_types::error::CoreError> {
        if target_format != TargetFormat::Anthropic
            || !body
                .windows(b"\"thinking\"".len())
                .any(|w| w == b"\"thinking\"")
        {
            return Ok(body);
        }
        let effort = resolved_target.target.thinking_effort.as_deref();
        crate::adapters::traits::patch_json_request_body_if_changed(body, |obj| {
            patch_minimax_thinking_object(obj, effort)
        })
    }

    fn models_url(&self) -> Option<String> {
        Some("https://api.minimax.io/v1/models".to_string())
    }

    async fn fetch_models(
        &self,
        upstream_client: &Arc<UpstreamClient>,
        api_key: &str,
    ) -> Result<Vec<DiscoveredModel>> {
        models::fetch_minimax_models_pipeline(upstream_client, api_key).await
    }

    async fn fetch_quota_with_proxy(
        &self,
        upstream_client: &Arc<UpstreamClient>,
        api_key: &str,
        access_token: Option<&str>,
        provider_specific: Option<&str>,
        proxy_url: Option<&str>,
    ) -> Option<Result<openproxy_types::AccountQuota>> {
        Some(
            self.fetch_minimax_quota_unified(
                upstream_client,
                api_key,
                access_token,
                provider_specific,
                proxy_url,
            )
            .await,
        )
    }
}

const MAX_QUOTA_ERROR_BODY_BYTES: usize = 256;

fn is_china_region(region: Option<&str>) -> bool {
    region.is_some_and(|r| {
        matches!(
            r.trim().to_ascii_lowercase().as_str(),
            "cn" | "china" | "minimax-cn"
        )
    })
}

fn minimax_oauth_quota_urls(region: Option<&str>) -> [&'static str; 2] {
    if is_china_region(region) {
        [
            "https://api.minimaxi.com/v1/api/openplatform/coding_plan/remains",
            "https://www.minimaxi.com/v1/api/openplatform/coding_plan/remains",
        ]
    } else {
        [
            "https://api.minimax.io/v1/api/openplatform/coding_plan/remains",
            "https://platform.minimax.io/v1/api/openplatform/coding_plan/remains",
        ]
    }
}

fn minimax_api_key_quota_urls(region: Option<&str>) -> [&'static str; 2] {
    if is_china_region(region) {
        [
            "https://api.minimaxi.com/v1/token_plan/remains",
            "https://api.minimaxi.com/v1/coding_plan/remains",
        ]
    } else {
        [
            "https://api.minimax.io/v1/token_plan/remains",
            "https://api.minimax.io/v1/coding_plan/remains",
        ]
    }
}

fn sanitize_quota_error_snippet(bytes: &[u8]) -> String {
    let capped = bytes
        .get(..bytes.len().min(MAX_QUOTA_ERROR_BODY_BYTES))
        .unwrap_or(bytes);
    let text = String::from_utf8_lossy(capped);
    let mut out = String::new();
    let mut prev_space = false;
    for ch in text.chars() {
        let mapped = if ch.is_control() || ch.is_whitespace() {
            ' '
        } else {
            ch
        };
        if mapped == ' ' {
            if !prev_space && !out.is_empty() {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(mapped);
            prev_space = false;
        }
    }
    out.trim_end().to_string()
}

async fn format_non_success_quota_error(
    url: &str,
    response: crate::upstream::UpstreamResponse,
) -> (u16, CoreError) {
    let status = response.status.as_u16();
    let content_type = response
        .headers
        .get(http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let allow = response
        .headers
        .get(http::header::ALLOW)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);
    let body_snippet = response
        .collect()
        .await
        .ok()
        .map(|b| sanitize_quota_error_snippet(&b))
        .unwrap_or_default();

    let mut msg = format!("{url}: status {status}");
    if let Some(ct) = content_type {
        let _ = std::fmt::Write::write_fmt(&mut msg, format_args!(" content-type={ct}"));
    }
    if let Some(allow_hdr) = allow {
        let _ = std::fmt::Write::write_fmt(&mut msg, format_args!(" allow={allow_hdr}"));
    }
    if !body_snippet.is_empty() {
        let _ = std::fmt::Write::write_fmt(&mut msg, format_args!(" body={body_snippet}"));
    }
    (status, CoreError::UpstreamConnection(msg))
}

fn build_minimax_quota_request(
    url: &str,
    bearer: &str,
    op_group_id: Option<&str>,
    proxy_url: Option<&str>,
) -> UpstreamRequest {
    let mut req = UpstreamRequest::get_json(url);
    req.headers.insert(
        http::header::ACCEPT,
        http::HeaderValue::from_static("application/json"),
    );
    req.headers.insert(
        http::header::USER_AGENT,
        http::HeaderValue::from_static("MiniMaxCode"),
    );
    if let Ok(val) = crate::upstream::bearer_header_value(bearer) {
        req.headers.insert(http::header::AUTHORIZATION, val);
    }
    if let Some(gid) = op_group_id
        && let Ok(val) = http::HeaderValue::from_str(gid)
    {
        req.headers
            .insert(http::HeaderName::from_static("x-group-id"), val);
    }
    req.proxy = proxy_url.map(ToString::to_string);
    req
}

async fn fetch_minimax_oauth_quota_from_urls(
    upstream: &Arc<UpstreamClient>,
    urls: &[&str],
    token: &str,
    op_group_id: Option<&str>,
    tier: Option<String>,
    proxy_url: Option<&str>,
) -> Result<openproxy_types::AccountQuota> {
    let mut last_err: Option<CoreError> = None;
    for (idx, url) in urls.iter().enumerate() {
        let has_fallback = idx + 1 < urls.len();
        let req = build_minimax_quota_request(url, token, op_group_id, proxy_url);
        let cancel = CancellationToken::new();
        let response = match upstream.call(req, TimeoutProfile::Quota, cancel).await {
            Ok(resp) => resp,
            Err(e) => {
                let err = e.to_core_error(url);
                if has_fallback {
                    last_err = Some(err);
                    continue;
                }
                return Err(err);
            }
        };

        if !response.status.is_success() {
            let (status, err) = format_non_success_quota_error(url, response).await;
            if has_fallback && matches!(status, 404 | 405) {
                last_err = Some(err);
                continue;
            }
            return Err(err);
        }

        let body_bytes = response.collect().await.map_err(|e| e.to_core_error(url))?;
        let json: serde_json::Value = serde_json::from_slice(&body_bytes).ctx_parse(url)?;

        let mut quota = parse_minimax_quota(&json, url)?;
        if quota.plan_name.is_none() && tier.is_some() {
            quota.plan_name = tier;
        }
        return Ok(quota);
    }

    Err(last_err.unwrap_or_else(|| {
        CoreError::UpstreamConnection("minimax quota: no candidate URLs configured".into())
    }))
}

impl MiniMaxAdapter {
    async fn fetch_minimax_quota_unified(
        &self,
        upstream: &Arc<UpstreamClient>,
        api_key: &str,
        access_token: Option<&str>,
        provider_specific: Option<&str>,
        proxy_url: Option<&str>,
    ) -> Result<openproxy_types::AccountQuota> {
        let (op_group_id, region, tier) = parse_minimax_meta(provider_specific);
        let token = access_token.map(str::trim).filter(|t| !t.is_empty());
        if let Some(token) = token {
            let urls = minimax_oauth_quota_urls(region.as_deref());
            return fetch_minimax_oauth_quota_from_urls(
                upstream,
                &urls,
                token,
                op_group_id.as_deref(),
                tier,
                proxy_url,
            )
            .await;
        }

        self.fetch_minimax_quota_local(upstream, api_key, region.as_deref(), proxy_url)
            .await
    }

    async fn fetch_minimax_quota_local(
        &self,
        upstream: &Arc<UpstreamClient>,
        api_key: &str,
        region: Option<&str>,
        proxy_url: Option<&str>,
    ) -> Result<openproxy_types::AccountQuota> {
        let urls = minimax_api_key_quota_urls(region);

        let mut last_err: Option<String> = None;
        for url in &urls {
            match self
                .fetch_minimax_from_url_local(upstream, api_key, url, proxy_url)
                .await
            {
                Ok(quota) => return Ok(quota),
                Err(e) => last_err = Some(e.to_string()),
            }
        }

        Ok(openproxy_types::AccountQuota {
            session_used: None,
            session_limit: None,
            session_reset_at: None,
            weekly_used: None,
            weekly_limit: None,
            weekly_reset_at: None,
            plan_name: None,
            last_fetched_at: openproxy_types::now_unix_secs_str(),
            fetch_error: Some(last_err.unwrap_or_else(|| "unknown error".into())),
            pools: None,
            model_details: None,
        })
    }

    async fn fetch_minimax_from_url_local(
        &self,
        upstream: &Arc<UpstreamClient>,
        api_key: &str,
        url: &str,
        proxy_url: Option<&str>,
    ) -> Result<openproxy_types::AccountQuota> {
        let body = send_minimax_quota_request(upstream, api_key, url, proxy_url).await?;
        let json: serde_json::Value = serde_json::from_slice(&body).ctx_parse(url)?;
        parse_minimax_quota(&json, url)
    }
}

async fn send_minimax_quota_request(
    upstream: &Arc<UpstreamClient>,
    api_key: &str,
    url: &str,
    proxy_url: Option<&str>,
) -> Result<bytes::Bytes> {
    let req = build_minimax_quota_request(url, api_key, None, proxy_url);
    let cancel = CancellationToken::new();
    let response = upstream
        .call(req, TimeoutProfile::Quota, cancel)
        .await
        .map_err(|e| e.to_core_error(url))?;

    if !response.status.is_success() {
        let (_, err) = format_non_success_quota_error(url, response).await;
        return Err(err);
    }

    response.collect().await.map_err(|e| e.to_core_error(url))
}

fn is_preferred_minimax_model(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower == "general" || lower == "coding-plan"
}

fn is_secondary_minimax_model(name: &str) -> bool {
    name.to_ascii_lowercase().starts_with("minimax-m")
}

fn select_minimax_quota_entry(entries: &[serde_json::Value]) -> Option<&serde_json::Value> {
    entries
        .iter()
        .find(|e| {
            let name = e.get("model_name").and_then(|v| v.as_str()).unwrap_or("");
            is_preferred_minimax_model(name)
        })
        .or_else(|| {
            entries.iter().find(|e| {
                let name = e.get("model_name").and_then(|v| v.as_str()).unwrap_or("");
                is_secondary_minimax_model(name)
            })
        })
        .or_else(|| entries.first())
}

fn parse_minimax_quota(
    body: &serde_json::Value,
    url: &str,
) -> Result<openproxy_types::AccountQuota> {
    if let Some(base_resp) = body.get("base_resp") {
        let code = base_resp
            .get("status_code")
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        if code != 0 {
            if code == 2062 {
                return Ok(openproxy_types::AccountQuota::with_plan("Free"));
            }
            let msg = base_resp
                .get("status_msg")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown error");
            return Err(CoreError::UpstreamConnection(format!(
                "{url}: [{code}] {msg}"
            )));
        }
    }

    let plan_name = body
        .get("plan_name")
        .and_then(|v| v.as_str())
        .map(std::string::ToString::to_string);

    let entries = body
        .get("model_remains")
        .and_then(|v| v.as_array())
        .ok_or_else(|| CoreError::Parse(format!("{url}: missing 'model_remains' array")))?;

    if entries.is_empty() {
        return Err(CoreError::Parse(format!("{url}: empty model_remains")));
    }

    let target = select_minimax_quota_entry(entries)
        .ok_or_else(|| CoreError::Parse(format!("{url}: no valid model entry")))?;

    let (session_used, session_limit) = extract_used_limit(
        target,
        "current_interval_usage_count",
        "current_interval_total_count",
        "current_interval_remaining_percent",
    );
    let (weekly_used, weekly_limit) = extract_used_limit(
        target,
        "current_weekly_usage_count",
        "current_weekly_total_count",
        "current_weekly_remaining_percent",
    );

    let session_reset_at = extract_reset_timestamp(target, "end_time", "remains_time");
    let weekly_reset_at = extract_reset_timestamp(target, "weekly_end_time", "weekly_remains_time");

    Ok(openproxy_types::AccountQuota {
        session_used,
        session_limit,
        session_reset_at,
        weekly_used,
        weekly_limit,
        weekly_reset_at,
        plan_name,
        last_fetched_at: openproxy_types::now_unix_secs_str(),
        fetch_error: None,
        pools: None,
        model_details: None,
    })
}

fn extract_reset_timestamp(
    entry: &serde_json::Value,
    end_time_key: &str,
    remains_time_key: &str,
) -> Option<String> {
    if let Some(end_ms) = entry
        .get(end_time_key)
        .and_then(serde_json::Value::as_i64)
        .filter(|&v| v > 0)
    {
        return ms_epoch_to_secs_str(end_ms);
    }
    if let Some(remains_ms) = entry
        .get(remains_time_key)
        .and_then(serde_json::Value::as_i64)
        .filter(|&v| v > 0)
    {
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let delta_secs = (remains_ms / 1000) as u64;
        return Some((now_secs + delta_secs).to_string());
    }
    None
}

fn extract_used_limit(
    entry: &serde_json::Value,
    used_count_key: &str,
    limit_count_key: &str,
    remaining_pct_key: &str,
) -> (Option<i64>, Option<i64>) {
    let used = entry
        .get(used_count_key)
        .and_then(serde_json::Value::as_i64);
    let limit = entry
        .get(limit_count_key)
        .and_then(serde_json::Value::as_i64);
    if let (Some(u), Some(l)) = (used, limit)
        && l > 0
    {
        return (Some(u), Some(l));
    }

    let remaining = entry
        .get(remaining_pct_key)
        .and_then(serde_json::Value::as_i64);
    if let Some(rp) = remaining
        && (0..=100).contains(&rp)
    {
        let used_calc = (100 - rp).max(0);
        return (Some(used_calc), Some(100));
    }

    (None, None)
}

fn ms_epoch_to_secs_str(ms: i64) -> Option<String> {
    let secs = ms.checked_div(1000)?;
    Some(secs.to_string())
}

fn parse_minimax_meta(
    provider_specific: Option<&str>,
) -> (Option<String>, Option<String>, Option<String>) {
    let Some(raw) = provider_specific else {
        return (None, None, None);
    };
    let Ok(json) = serde_json::from_str::<serde_json::Value>(raw) else {
        return (None, None, None);
    };
    let op_group = json
        .get("op_group_id")
        .and_then(serde_json::Value::as_str)
        .map(std::string::ToString::to_string);
    let region = json
        .get("region")
        .and_then(serde_json::Value::as_str)
        .map(std::string::ToString::to_string);
    let tier = json
        .get("token_plan_tier")
        .and_then(serde_json::Value::as_str)
        .map(std::string::ToString::to_string);
    (op_group, region, tier)
}

#[cfg(test)]
#[path = "../../../tests/unit/adapters__minimax__tests.rs"]
mod tests;
