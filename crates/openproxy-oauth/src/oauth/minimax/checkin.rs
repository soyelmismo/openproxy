//! MiniMax daily check-in (signin) status checking and reward claiming.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use super::matrix::{
    MiniMaxRegion, build_public_gateway_get_request_with_origin,
    build_public_gateway_post_request_with_origin,
};
use crate::error::{CoreError, Result};
use openproxy_adapters::upstream::{CancellationToken, TimeoutProfile, UpstreamClient};
use serde::{Deserialize, Serialize};

const STATUS_PATH: &str = "/minimax-cloud/api/v1/signin/status";
const CLAIM_PATH: &str = "/minimax-cloud/api/v1/signin/claim";
const MAX_ERROR_BODY_BYTES: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SigninDayStatus {
    Upcoming = 1,
    Claimable = 2,
    Claimed = 3,
    Disabled = 4,
}

impl SigninDayStatus {
    pub fn from_u8(v: u8) -> Self {
        match v {
            2 => Self::Claimable,
            3 => Self::Claimed,
            4 => Self::Disabled,
            _ => Self::Upcoming,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClaimResult {
    Claimed = 1,
    AlreadyClaimed = 2,
    Unknown = 0,
}

impl ClaimResult {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Claimed,
            2 => Self::AlreadyClaimed,
            _ => Self::Unknown,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SigninDayItem {
    pub day_no: u8,
    pub points: i64,
    #[serde(default)]
    pub bonus_points: Option<i64>,
    pub status: u8,
    #[serde(default)]
    pub is_today: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SigninPanel {
    #[serde(default)]
    pub scene: Option<u8>,
    pub days: Vec<SigninDayItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClaimSigninData {
    #[serde(default)]
    pub claim_id: String,
    pub claim_result: u8,
    #[serde(default)]
    pub day_no: u8,
    #[serde(default)]
    pub points: i64,
    #[serde(default)]
    pub expire_at_ms: i64,
    #[serde(default)]
    pub panel: Option<SigninPanel>,
}

impl ClaimSigninData {
    pub fn result_kind(&self) -> ClaimResult {
        ClaimResult::from_u8(self.claim_result)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DailyCheckinSummary {
    pub already_claimed: bool,
    pub claimed_today: bool,
    pub points_claimed: i64,
    pub streak_days: u8,
    pub message: String,
}

fn current_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn sanitize_error_snippet(raw: &str, max_bytes: usize) -> String {
    let mut out = String::new();
    let mut prev_space = false;
    for ch in raw.chars() {
        let mapped = if ch.is_control() || ch.is_whitespace() {
            ' '
        } else {
            ch
        };
        if mapped == ' ' {
            if !prev_space && !out.is_empty() {
                if out.len() + 1 > max_bytes {
                    break;
                }
                out.push(' ');
                prev_space = true;
            }
        } else {
            if out.len() + mapped.len_utf8() > max_bytes {
                break;
            }
            out.push(mapped);
            prev_space = false;
        }
    }
    let trimmed = out.trim_end();
    if trimmed.is_empty() {
        "(empty body)".to_string()
    } else {
        trimmed.to_string()
    }
}

fn format_checkin_http_error_body(body_bytes: &[u8]) -> String {
    if let Ok(json) = serde_json::from_slice::<serde_json::Value>(body_bytes)
        && let Some(base_resp) = json.get("base_resp")
    {
        let code = base_resp
            .get("status_code")
            .and_then(serde_json::Value::as_i64);
        let msg = base_resp
            .get("status_msg")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(code) = code {
            let msg_text = msg.unwrap_or("error");
            return sanitize_error_snippet(&format!("[{code}] {msg_text}"), MAX_ERROR_BODY_BYTES);
        }
        if let Some(msg_text) = msg {
            return sanitize_error_snippet(msg_text, MAX_ERROR_BODY_BYTES);
        }
    }

    let bounded = body_bytes
        .get(..body_bytes.len().min(MAX_ERROR_BODY_BYTES))
        .unwrap_or(body_bytes);
    let lossy = String::from_utf8_lossy(bounded);
    sanitize_error_snippet(&lossy, MAX_ERROR_BODY_BYTES)
}

async fn call_checkin_api<T: serde::de::DeserializeOwned>(
    upstream: &Arc<UpstreamClient>,
    req: openproxy_adapters::upstream::UpstreamRequest,
    op: &str,
) -> Result<T> {
    let cancel = CancellationToken::new();
    let resp = upstream
        .call(req, TimeoutProfile::Quota, cancel)
        .await
        .map_err(|e| CoreError::UpstreamConnection(format!("{op}: {e}")))?;

    if !resp.status.is_success() {
        let status = resp.status.as_u16();
        let body_bytes = resp.collect().await.unwrap_or_default();
        let detail = format_checkin_http_error_body(&body_bytes);
        return Err(CoreError::upstream_error(
            status, "minimax", op, detail, false,
        ));
    }

    let body_bytes = resp
        .collect()
        .await
        .map_err(|e| CoreError::UpstreamConnection(format!("{op} read: {e}")))?;

    let json: serde_json::Value = serde_json::from_slice(&body_bytes)
        .map_err(|e| CoreError::Parse(format!("{op} parse: {e}")))?;

    if let Some(base_resp) = json.get("base_resp") {
        let code = base_resp
            .get("status_code")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(0);
        if code != 0 {
            let msg = base_resp
                .get("status_msg")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("error");
            return Err(CoreError::UpstreamConnection(format!(
                "{op} failed: [{code}] {msg}"
            )));
        }
    }

    let data = json
        .get("data")
        .ok_or_else(|| CoreError::Parse(format!("{op} missing 'data'")))?;

    serde_json::from_value::<T>(data.clone())
        .map_err(|e| CoreError::Parse(format!("{op} data parse: {e}")))
}

async fn fetch_signin_panel_at_origin(
    upstream: &Arc<UpstreamClient>,
    origin: &str,
    token: &str,
    user_id: &str,
    region: MiniMaxRegion,
    proxy_url: Option<&str>,
) -> Result<SigninPanel> {
    let now_ms = current_now_ms();
    let mut req = build_public_gateway_get_request_with_origin(
        origin,
        region,
        STATUS_PATH,
        token,
        user_id,
        now_ms,
    );
    req.proxy = proxy_url.map(ToString::to_string);
    call_checkin_api(upstream, req, "minimax checkin status").await
}

/// 7-day sign-in panel plus today's status.
pub async fn fetch_signin_panel(
    upstream: &Arc<UpstreamClient>,
    token: &str,
    user_id: &str,
    region: MiniMaxRegion,
) -> Result<SigninPanel> {
    fetch_signin_panel_with_proxy(upstream, token, user_id, region, None).await
}

/// 7-day sign-in panel plus today's status, routing through an optional proxy.
pub async fn fetch_signin_panel_with_proxy(
    upstream: &Arc<UpstreamClient>,
    token: &str,
    user_id: &str,
    region: MiniMaxRegion,
    proxy_url: Option<&str>,
) -> Result<SigninPanel> {
    let origin = region.resolved_gateway_origin();
    fetch_signin_panel_at_origin(upstream, &origin, token, user_id, region, proxy_url).await
}

async fn claim_signin_at_origin(
    upstream: &Arc<UpstreamClient>,
    origin: &str,
    token: &str,
    user_id: &str,
    region: MiniMaxRegion,
    proxy_url: Option<&str>,
) -> Result<ClaimSigninData> {
    let now_ms = current_now_ms();
    let mut req = build_public_gateway_post_request_with_origin(
        origin, region, CLAIM_PATH, token, user_id, "{}", now_ms,
    );
    req.proxy = proxy_url.map(ToString::to_string);
    call_checkin_api(upstream, req, "minimax checkin claim").await
}

/// Claim today's sign-in reward.
pub async fn claim_signin(
    upstream: &Arc<UpstreamClient>,
    token: &str,
    user_id: &str,
    region: MiniMaxRegion,
) -> Result<ClaimSigninData> {
    claim_signin_with_proxy(upstream, token, user_id, region, None).await
}

/// Claim today's sign-in reward, routing through an optional proxy.
pub async fn claim_signin_with_proxy(
    upstream: &Arc<UpstreamClient>,
    token: &str,
    user_id: &str,
    region: MiniMaxRegion,
    proxy_url: Option<&str>,
) -> Result<ClaimSigninData> {
    let origin = region.resolved_gateway_origin();
    claim_signin_at_origin(upstream, &origin, token, user_id, region, proxy_url).await
}

/// Consecutive sign-in streak in days.
pub fn calculate_streak(days: &[SigninDayItem]) -> u8 {
    let mut sorted = days.to_vec();
    sorted.sort_by_key(|d| d.day_no);

    let Some(today_idx) = sorted.iter().position(|d| d.is_today) else {
        return 0;
    };
    let Some(today_item) = sorted.get(today_idx) else {
        return 0;
    };

    let end_exclusive = if today_item.status == SigninDayStatus::Claimed as u8 {
        today_idx.saturating_add(1)
    } else if today_item.status == SigninDayStatus::Claimable as u8 && today_idx > 0 {
        today_idx
    } else {
        return 0;
    };

    let mut streak: u8 = 0;
    if let Some(prefix) = sorted.get(..end_exclusive) {
        for day in prefix.iter().rev() {
            if day.status == SigninDayStatus::Claimed as u8 {
                streak = streak.saturating_add(1);
            } else {
                break;
            }
        }
    }
    streak
}

async fn execute_daily_checkin_at_origin(
    upstream: &Arc<UpstreamClient>,
    origin: &str,
    token: &str,
    user_id: &str,
    region: MiniMaxRegion,
    proxy_url: Option<&str>,
) -> Result<DailyCheckinSummary> {
    let panel =
        fetch_signin_panel_at_origin(upstream, origin, token, user_id, region, proxy_url).await?;
    let today = panel.days.iter().find(|d| d.is_today);

    let is_claimable = today.is_some_and(|d| d.status == SigninDayStatus::Claimable as u8);
    let is_already_claimed = today.is_some_and(|d| d.status == SigninDayStatus::Claimed as u8);

    if is_already_claimed {
        let streak = calculate_streak(&panel.days);
        return Ok(DailyCheckinSummary {
            already_claimed: true,
            claimed_today: true,
            points_claimed: 0,
            streak_days: streak,
            message: format!("Today's check-in already completed. Current streak: {streak} days"),
        });
    }

    if is_claimable {
        let claim =
            claim_signin_at_origin(upstream, origin, token, user_id, region, proxy_url).await?;
        return match claim.result_kind() {
            ClaimResult::AlreadyClaimed => {
                let streak = claim.panel.as_ref().map_or_else(
                    || calculate_streak(&panel.days),
                    |p| calculate_streak(&p.days),
                );
                Ok(DailyCheckinSummary {
                    already_claimed: true,
                    claimed_today: true,
                    points_claimed: 0,
                    streak_days: streak,
                    message: format!(
                        "Today's check-in already completed. Current streak: {streak} days"
                    ),
                })
            }
            ClaimResult::Claimed => {
                let streak = claim.panel.as_ref().map_or_else(
                    || calculate_streak(&panel.days).saturating_add(1),
                    |p| calculate_streak(&p.days),
                );
                Ok(DailyCheckinSummary {
                    already_claimed: false,
                    claimed_today: true,
                    points_claimed: claim.points,
                    streak_days: streak,
                    message: format!(
                        "Successfully claimed daily check-in (day {}): +{} points! Streak: {} days",
                        claim.day_no, claim.points, streak
                    ),
                })
            }
            ClaimResult::Unknown => {
                let streak = claim.panel.as_ref().map_or_else(
                    || calculate_streak(&panel.days),
                    |p| calculate_streak(&p.days),
                );
                Ok(DailyCheckinSummary {
                    already_claimed: false,
                    claimed_today: false,
                    points_claimed: 0,
                    streak_days: streak,
                    message: format!(
                        "Unexpected check-in claim result ({}). Current streak: {streak} days",
                        claim.claim_result
                    ),
                })
            }
        };
    }

    let streak = calculate_streak(&panel.days);
    Ok(DailyCheckinSummary {
        already_claimed: false,
        claimed_today: false,
        points_claimed: 0,
        streak_days: streak,
        message: format!("No claimable check-in available. Current streak: {streak} days"),
    })
}

/// Daily check-in for an account: read the status, claim when claimable.
pub async fn execute_daily_checkin(
    upstream: &Arc<UpstreamClient>,
    token: &str,
    user_id: &str,
    region: MiniMaxRegion,
) -> Result<DailyCheckinSummary> {
    execute_daily_checkin_with_proxy(upstream, token, user_id, region, None).await
}

/// Daily check-in for an account with optional proxy routing: read the status, claim when claimable.
pub async fn execute_daily_checkin_with_proxy(
    upstream: &Arc<UpstreamClient>,
    token: &str,
    user_id: &str,
    region: MiniMaxRegion,
    proxy_url: Option<&str>,
) -> Result<DailyCheckinSummary> {
    let origin = region.resolved_gateway_origin();
    execute_daily_checkin_at_origin(upstream, &origin, token, user_id, region, proxy_url).await
}

#[cfg(test)]
#[path = "../../../tests/unit/oauth__minimax__checkin.rs"]
mod tests;
