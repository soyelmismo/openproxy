//! Business error codes and JSON error-code extraction for CodeBuddy.

/// Known business error codes from CodeBuddy / Tencent Cloud Copilot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodeBuddyErrorCode {
    // Protocol constraints
    NonStreamNotSupported = 11101,
    FirstMessageNotSystemPrompt = 11128,
    // 6000..=6008 rate limits
    CraftRateLimit = 6000,
    CraftRateTPSLimit = 6001,
    CraftRateTPMLimit = 6002,
    CraftRateTPHLimit = 6003,
    CraftRateTPDLimit = 6004,
    CraftRateRPSLimit = 6005,
    CraftRateRPMLimit = 6006,
    CraftRateRPHLimit = 6007,
    CraftRateRPDLimit = 6008,

    // Quota & credits
    UsageLimitExceeded = 14001,
    ConversationChatTooMany = 14002,
    RateLimitError = 14003,
    UsageLimitExceededEnterprise = 14012,
    UsageLimitExceededTencent = 14013,
    UsageLimitEnterpriseExhausted = 14014,
    UsageLimitLicenseExpired = 14015,
    UsageLimitEnterpriseNotActivated = 14016,
    UsageLimitUserNotActivated = 14017,
    UsageLimitUserExhausted = 14018,
    UsageLimitNoTokenBudget = 14019,

    // Session & web search & context
    ConversationLimitExceeded = 10105,
    WebSearchRateLimit = 15001,
    ContextTooLong = 11115,

    // Auth
    AuthForbidden1 = 11140,
    ModelBehaviorError = 11141,
    AuthForbidden2 = 11142,
}

impl CodeBuddyErrorCode {
    pub fn from_code(code: u32) -> Option<Self> {
        match code {
            6000 => Some(Self::CraftRateLimit),
            6001 => Some(Self::CraftRateTPSLimit),
            6002 => Some(Self::CraftRateTPMLimit),
            6003 => Some(Self::CraftRateTPHLimit),
            6004 => Some(Self::CraftRateTPDLimit),
            6005 => Some(Self::CraftRateRPSLimit),
            6006 => Some(Self::CraftRateRPMLimit),
            6007 => Some(Self::CraftRateRPHLimit),
            6008 => Some(Self::CraftRateRPDLimit),
            14001 => Some(Self::UsageLimitExceeded),
            14002 => Some(Self::ConversationChatTooMany),
            14003 => Some(Self::RateLimitError),
            14012 => Some(Self::UsageLimitExceededEnterprise),
            14013 => Some(Self::UsageLimitExceededTencent),
            14014 => Some(Self::UsageLimitEnterpriseExhausted),
            14015 => Some(Self::UsageLimitLicenseExpired),
            14016 => Some(Self::UsageLimitEnterpriseNotActivated),
            14017 => Some(Self::UsageLimitUserNotActivated),
            14018 => Some(Self::UsageLimitUserExhausted),
            14019 => Some(Self::UsageLimitNoTokenBudget),
            10105 => Some(Self::ConversationLimitExceeded),
            15001 => Some(Self::WebSearchRateLimit),
            11101 => Some(Self::NonStreamNotSupported),
            11128 => Some(Self::FirstMessageNotSystemPrompt),
            11115 => Some(Self::ContextTooLong),
            11140 => Some(Self::AuthForbidden1),
            11141 => Some(Self::ModelBehaviorError),
            11142 => Some(Self::AuthForbidden2),
            _ => None,
        }
    }

    pub fn is_rate_limit(self) -> bool {
        matches!(
            self,
            Self::CraftRateLimit
                | Self::CraftRateTPSLimit
                | Self::CraftRateTPMLimit
                | Self::CraftRateTPHLimit
                | Self::CraftRateTPDLimit
                | Self::CraftRateRPSLimit
                | Self::CraftRateRPMLimit
                | Self::CraftRateRPHLimit
                | Self::CraftRateRPDLimit
                | Self::RateLimitError
                | Self::WebSearchRateLimit
        )
    }

    pub fn is_credits_exhausted(self) -> bool {
        matches!(
            self,
            Self::UsageLimitExceeded
                | Self::ConversationChatTooMany
                | Self::UsageLimitExceededEnterprise
                | Self::UsageLimitExceededTencent
                | Self::UsageLimitEnterpriseExhausted
                | Self::UsageLimitUserExhausted
                | Self::UsageLimitNoTokenBudget
        )
    }

    pub fn is_auth_error(self) -> bool {
        matches!(
            self,
            Self::UsageLimitLicenseExpired
                | Self::UsageLimitEnterpriseNotActivated
                | Self::UsageLimitUserNotActivated
                | Self::AuthForbidden1
                | Self::AuthForbidden2
        )
    }

    pub fn error_subcategory(self) -> &'static str {
        match self {
            Self::CraftRateLimit
            | Self::CraftRateTPSLimit
            | Self::CraftRateTPMLimit
            | Self::CraftRateTPHLimit
            | Self::CraftRateTPDLimit => "quota_token_limit",
            Self::CraftRateRPSLimit
            | Self::CraftRateRPMLimit
            | Self::CraftRateRPHLimit
            | Self::CraftRateRPDLimit
            | Self::RateLimitError => "quota_request_limit",
            Self::UsageLimitExceeded
            | Self::ConversationChatTooMany
            | Self::UsageLimitExceededEnterprise
            | Self::UsageLimitExceededTencent
            | Self::UsageLimitEnterpriseExhausted
            | Self::UsageLimitUserExhausted
            | Self::UsageLimitNoTokenBudget => "quota_balance_exhausted",
            Self::UsageLimitLicenseExpired => "auth_expired",
            Self::UsageLimitEnterpriseNotActivated | Self::UsageLimitUserNotActivated => {
                "quota_not_activated"
            }
            Self::ConversationLimitExceeded => "quota_active_session",
            Self::WebSearchRateLimit => "quota_web_search",
            Self::NonStreamNotSupported => "non_stream_not_supported",
            Self::FirstMessageNotSystemPrompt => "first_message_not_system_prompt",
            Self::ContextTooLong => "model_input_too_long",
            Self::AuthForbidden1 | Self::AuthForbidden2 => "auth_forbidden",
            Self::ModelBehaviorError => "model_behavior_error",
        }
    }

    pub fn to_upstream_error_class(self) -> openproxy_types::UpstreamErrorClass {
        if self.is_rate_limit() || self.is_credits_exhausted() {
            openproxy_types::UpstreamErrorClass::ResourceExhausted
        } else if self.is_auth_error() {
            openproxy_types::UpstreamErrorClass::PermissionDenied
        } else if self == Self::ContextTooLong || self == Self::NonStreamNotSupported {
            openproxy_types::UpstreamErrorClass::InvalidPayload
        } else if self == Self::FirstMessageNotSystemPrompt {
            // Error 11128: histéricamente "first message is not system prompt", pero Tencent
            // también lo usa como "request illegal" por channel verification ("This call failed
            // channel verification, possibly because it was not sent from an official client").
            // Clasificado como ValidationRequired para que el combo descarte la cuenta/target
            // actual y rote de inmediato a la siguiente en lugar de fallar la petición completa
            // al cliente como error de payload.
            openproxy_types::UpstreamErrorClass::ValidationRequired
        } else {
            openproxy_types::UpstreamErrorClass::Generic
        }
    }
}

fn extract_biz_code(val: &serde_json::Value, max_depth: usize) -> Option<u32> {
    if max_depth == 0 {
        return None;
    }
    // >= 1000 excludes HTTP status codes and JSON-RPC codes.
    for key in ["code", "errcode"] {
        if let Some(num) = val.get(key).and_then(serde_json::Value::as_i64)
            && (1_000..=(u32::MAX as i64)).contains(&num)
        {
            return Some(num as u32);
        }
        if let Some(s) = val.get(key).and_then(serde_json::Value::as_str)
            && let Ok(num) = s.parse::<u32>()
            && num >= 1_000
        {
            return Some(num);
        }
    }
    // Descend into nested JSON-RPC shells and Axios error envelopes.
    for key in ["data", "error", "response"] {
        if let Some(child) = val.get(key)
            && let Some(code) = extract_biz_code(child, max_depth - 1)
        {
            return Some(code);
        }
    }
    None
}

pub fn parse_codebuddy_error_code(body: &str) -> Option<u32> {
    let val: serde_json::Value = serde_json::from_str(body).ok()?;
    extract_biz_code(&val, 6)
}
