use super::{antigravity_account_matches, claude_code_account_matches};
use crate::account_scanner::DiscoveredAccount;
use openproxy_types::{Account, AccountId, HealthStatus, ProviderId};
use std::path::PathBuf;

fn test_account(email: Option<&str>, provider_specific: Option<&str>) -> Account {
    Account {
        id: AccountId(1),
        provider_id: ProviderId::new("claude-code"),
        label: None,
        priority: 0,
        extra_config_json: None,
        health_status: HealthStatus::Healthy,
        rate_limited_until: None,
        quota_session_used: None,
        quota_session_limit: None,
        quota_session_reset_at: None,
        quota_weekly_used: None,
        quota_weekly_limit: None,
        quota_weekly_reset_at: None,
        quota_plan_name: None,
        quota_last_fetched_at: None,
        quota_fetch_error: None,
        quota_model_details: None,
        quota_pools: None,
        auth_type: "oauth".into(),
        email: email.map(Into::into),
        oauth_scope: None,
        oauth_provider_specific: provider_specific.map(Into::into),
        expires_at: None,
        created_at: "2026-01-01T00:00:00Z".into(),
        current_proxy_id: None,
        active: true,
    }
}

fn test_discovered(email: Option<&str>, provider_specific: Option<&str>) -> DiscoveredAccount {
    DiscoveredAccount {
        provider_id: "claude-code".to_string(),
        label: "test".to_string(),
        access_token: "tok".to_string(),
        refresh_token: None,
        email: email.map(String::from),
        source_path: PathBuf::from("/tmp/test.json"),
        oauth_provider_specific: provider_specific.map(String::from),
        expires_at: None,
    }
}

#[test]
fn accounts_without_email_never_cross_match() {
    let acc = test_account(None, None);
    let disc = test_discovered(None, None);
    assert!(!claude_code_account_matches(&acc, &disc));
    assert!(!antigravity_account_matches(&acc, &disc));
}

#[test]
fn matching_emails_still_match_case_insensitively() {
    let acc = test_account(Some("Alice@Example.com"), None);
    let disc = test_discovered(Some("alice@example.com"), None);
    assert!(claude_code_account_matches(&acc, &disc));
    assert!(antigravity_account_matches(&acc, &disc));
}
