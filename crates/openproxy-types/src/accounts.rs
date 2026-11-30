use crate::ids::{AccountId, ProviderId};
use crate::quota::{ModelQuotaDetail, QuotaPool};
use serde::{Deserialize, Serialize};

impl_string_enum! {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
    #[serde(rename_all = "lowercase")]
    pub enum HealthStatus {
        Healthy => "healthy",
        Degraded => "degraded",
        Unhealthy => "unhealthy",
    }
    error: "health"
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Account {
    pub id: AccountId,
    pub provider_id: ProviderId,
    pub label: Option<Box<str>>,
    pub priority: i32,
    pub health_status: HealthStatus,
    pub extra_config_json: Option<Box<str>>,
    pub rate_limited_until: Option<Box<str>>,
    pub quota_session_used: Option<i64>,
    pub quota_session_limit: Option<i64>,
    pub quota_session_reset_at: Option<Box<str>>,
    pub quota_weekly_used: Option<i64>,
    pub quota_weekly_limit: Option<i64>,
    pub quota_weekly_reset_at: Option<Box<str>>,
    pub quota_plan_name: Option<Box<str>>,
    pub quota_last_fetched_at: Option<Box<str>>,
    pub quota_fetch_error: Option<Box<str>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_model_details: Option<Box<[ModelQuotaDetail]>>,
    /// Independently accounted Z.ai / ZCode entitlements. Additive: absent on
    /// every pre-existing row and in every pre-existing serialized `Account`,
    /// so old payloads still deserialize (`serde(default)`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_pools: Option<Box<[QuotaPool]>>,
    pub auth_type: Box<str>,
    pub email: Option<Box<str>>,
    pub oauth_scope: Option<Box<str>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oauth_provider_specific: Option<Box<str>>,
    pub expires_at: Option<Box<str>>,
    pub created_at: Box<str>,
    pub current_proxy_id: Option<Box<str>>,
    #[serde(default = "default_true")]
    pub active: bool,
}

impl std::fmt::Debug for Account {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Account")
            .field("id", &self.id)
            .field("provider_id", &self.provider_id)
            .field("label", &self.label)
            .field("priority", &self.priority)
            .field("health_status", &self.health_status)
            .field(
                "extra_config_json",
                &self.extra_config_json.as_ref().map(|_| "[REDACTED]"),
            )
            .field("rate_limited_until", &self.rate_limited_until)
            .field("quota_session_used", &self.quota_session_used)
            .field("quota_session_limit", &self.quota_session_limit)
            .field("quota_session_reset_at", &self.quota_session_reset_at)
            .field("quota_weekly_used", &self.quota_weekly_used)
            .field("quota_weekly_limit", &self.quota_weekly_limit)
            .field("quota_weekly_reset_at", &self.quota_weekly_reset_at)
            .field("quota_plan_name", &self.quota_plan_name)
            .field("quota_last_fetched_at", &self.quota_last_fetched_at)
            .field("quota_fetch_error", &self.quota_fetch_error)
            .field("quota_model_details", &self.quota_model_details)
            .field("quota_pools", &self.quota_pools)
            .field("auth_type", &self.auth_type)
            .field("email", &self.email)
            .field("oauth_scope", &self.oauth_scope)
            .field(
                "oauth_provider_specific",
                &self.oauth_provider_specific.as_ref().map(|_| "[REDACTED]"),
            )
            .field("expires_at", &self.expires_at)
            .field("created_at", &self.created_at)
            .field("current_proxy_id", &self.current_proxy_id)
            .field("active", &self.active)
            .finish()
    }
}

fn default_true() -> bool {
    true
}

/// Parameters for storing or updating OAuth tokens on an account.
#[derive(Clone, Copy, Default)]
pub struct StoreOAuthTokensParams<'a> {
    pub access_token: &'a str,
    pub refresh_token: Option<&'a str>,
    pub token_type: &'a str,
    pub expires_at: Option<&'a str>,
    pub scope: Option<&'a str>,
    pub provider_specific: Option<&'a str>,
    pub email: Option<&'a str>,
}

impl std::fmt::Debug for StoreOAuthTokensParams<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoreOAuthTokensParams")
            .field("access_token", &"[REDACTED]")
            .field("refresh_token", &self.refresh_token.map(|_| "[REDACTED]"))
            .field("token_type", &self.token_type)
            .field("expires_at", &self.expires_at)
            .field("scope", &self.scope)
            .field(
                "provider_specific",
                &self.provider_specific.map(|_| "[REDACTED]"),
            )
            .field("email", &self.email)
            .finish()
    }
}

#[cfg(test)]
#[path = "../tests/unit/accounts.rs"]
mod tests;
