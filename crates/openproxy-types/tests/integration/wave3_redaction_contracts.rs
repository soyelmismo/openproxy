//! Wave 3 integration and contract tests for `openproxy-types`:
//! - Comprehensive `Debug` secret redaction across all credential-bearing structs
//! - URL userinfo redaction in `redact_secrets` and `usage::redact_for_broadcast`

use std::collections::BTreeMap;

use openproxy_types::accounts::{Account, HealthStatus, StoreOAuthTokensParams};
use openproxy_types::backup::{BackupAccount, BackupBundle, BackupPayload, RestoreOptions};
use openproxy_types::config::{CreditsConfig, CreditsRpcFallback, ServerConfig};
use openproxy_types::context::{CustomProviderMeta, ResolvedTarget};
use openproxy_types::endpoint::EndpointKind;
use openproxy_types::ids::{AccountId, ProviderId, UsageId};
use openproxy_types::oauth::{DeviceAuthorizationResponse, TokenResponse};
use openproxy_types::redaction::redact_secrets;
use openproxy_types::usage::{RecentUsageRow, redact_for_broadcast};

fn assert_redacted(label: &str, debug_output: &str, secrets: &[&str]) {
    assert!(
        debug_output.contains("[REDACTED]"),
        "{label}: expected [REDACTED] marker in Debug output"
    );
    for secret in secrets {
        assert!(
            !debug_output.contains(secret),
            "{label}: leaked secret {secret:?} in Debug output"
        );
    }
}

#[test]
fn account_and_oauth_store_params_debug_redact_secrets() {
    let acc = Account {
        id: AccountId::new(7),
        provider_id: ProviderId::new("zai"),
        label: Some("prod".into()),
        priority: 1,
        health_status: HealthStatus::Healthy,
        extra_config_json: Some(r#"{"api_secret":"acct_extra_sec_01"}"#.into()),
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
        email: Some("ops@example.com".into()),
        oauth_scope: None,
        oauth_provider_specific: Some(r#"{"zcode_jwt_token":"acct_oauth_sec_02"}"#.into()),
        expires_at: None,
        created_at: "2026-11-30 00:00:00".into(),
        current_proxy_id: None,
        active: true,
    };
    assert_redacted(
        "Account",
        &format!("{acc:?}"),
        &["acct_extra_sec_01", "acct_oauth_sec_02"],
    );

    let params = StoreOAuthTokensParams {
        access_token: "store_at_sec_03",
        refresh_token: Some("store_rt_sec_04"),
        token_type: "Bearer",
        expires_at: Some("2026-12-01T00:00:00Z"),
        scope: Some("read"),
        provider_specific: Some("store_ps_sec_05"),
        email: Some("ops@example.com"),
    };
    assert_redacted(
        "StoreOAuthTokensParams",
        &format!("{params:?}"),
        &["store_at_sec_03", "store_rt_sec_04", "store_ps_sec_05"],
    );
}

#[test]
fn oauth_transfer_types_debug_redact_secrets() {
    let tok = TokenResponse {
        access_token: "oauth_at_sec_06".into(),
        token_type: "Bearer".into(),
        expires_in: Some(3600),
        refresh_token: Some("oauth_rt_sec_07".into()),
        scope: Some("openid".into()),
        id_token: Some("oauth_id_sec_08".into()),
    };
    assert_redacted(
        "TokenResponse",
        &format!("{tok:?}"),
        &["oauth_at_sec_06", "oauth_rt_sec_07", "oauth_id_sec_08"],
    );

    let dev = DeviceAuthorizationResponse {
        device_code: "dev_code_sec_09".into(),
        user_code: "WXYZ-1234".into(),
        verification_uri: "https://auth.example.com/device".into(),
        verification_uri_complete: Some(
            "https://auth.example.com/device?code=dev_uri_sec_10".into(),
        ),
        expires_in: Some(900),
        interval: Some(5),
    };
    assert_redacted(
        "DeviceAuthorizationResponse",
        &format!("{dev:?}"),
        &["dev_code_sec_09", "dev_uri_sec_10"],
    );
}

#[test]
fn backup_types_and_restore_options_debug_redact_secrets() {
    let acc = BackupAccount {
        id: 1,
        provider_id: ProviderId::new("openai"),
        api_key: Some("bkp_apikey_sec_11".into()),
        label: Some("main".into()),
        priority: 100,
        extra_config_json: Some("bkp_extra_sec_12".into()),
        health_status: "healthy".into(),
        rate_limited_until: None,
        auth_type: Some("oauth".into()),
        email: None,
        oauth_scope: None,
        oauth_provider_specific: Some("bkp_ps_sec_13".into()),
        expires_at: None,
        access_token: Some("bkp_at_sec_14".into()),
        refresh_token: Some("bkp_rt_sec_15".into()),
        current_proxy_id: None,
        extra_fields: BTreeMap::new(),
    };
    let acc_secrets = [
        "bkp_apikey_sec_11",
        "bkp_extra_sec_12",
        "bkp_ps_sec_13",
        "bkp_at_sec_14",
        "bkp_rt_sec_15",
    ];
    assert_redacted("BackupAccount", &format!("{acc:?}"), &acc_secrets);

    let payload = BackupPayload {
        accounts: vec![acc],
        ..BackupPayload::default()
    };
    assert_redacted("BackupPayload", &format!("{payload:?}"), &acc_secrets);

    let bundle = BackupBundle {
        version: 1,
        exported_at: "2026-11-30T00:00:00Z".into(),
        openproxy_version: "1.0.0".into(),
        encrypted: false,
        kdf: None,
        kdf_salt: None,
        kdf_iterations: None,
        nonce: None,
        ciphertext: None,
        payload: Some(payload),
    };
    assert_redacted("BackupBundle", &format!("{bundle:?}"), &acc_secrets);

    let opts = RestoreOptions {
        passphrase: Some("restore_pass_sec_16".into()),
        mode: Some("merge".into()),
    };
    assert_redacted(
        "RestoreOptions",
        &format!("{opts:?}"),
        &["restore_pass_sec_16"],
    );
}

#[test]
fn context_and_config_types_debug_redact_secrets() {
    let meta = CustomProviderMeta {
        access_token: "ctx_at_sec_17".into(),
        maybe_refresh: Some("ctx_rt_sec_18".into()),
        kiro_region: Some("us-east-1".into()),
        kiro_profile_arn: None,
        antigravity_project: Some("proj".into()),
        antigravity_metadata: Some("ctx_ag_sec_19".into()),
        codex_workspace_id: None,
        claude_account_uuid: None,
        claude_metadata: Some("ctx_cl_sec_20".into()),
        devin_device_seed: Some("ctx_devin_sec_21".into()),
    };
    let meta_secrets = [
        "ctx_at_sec_17",
        "ctx_rt_sec_18",
        "ctx_ag_sec_19",
        "ctx_cl_sec_20",
        "ctx_devin_sec_21",
    ];
    assert_redacted("CustomProviderMeta", &format!("{meta:?}"), &meta_secrets);

    let target = ResolvedTarget {
        api_key: "ctx_apikey_sec_22".into(),
        custom_meta: Some(Box::new(meta)),
        ..ResolvedTarget::default()
    };
    assert_redacted(
        "ResolvedTarget",
        &format!("{target:?}"),
        &[
            "ctx_apikey_sec_22",
            "ctx_at_sec_17",
            "ctx_rt_sec_18",
            "ctx_ag_sec_19",
            "ctx_cl_sec_20",
            "ctx_devin_sec_21",
        ],
    );

    let fallback = CreditsRpcFallback {
        url: "https://base-backup.g.alchemy.com/v2/rpc_fallback_sec_24".into(),
        max_block_chunk: 250,
    };
    assert_redacted(
        "CreditsRpcFallback",
        &format!("{fallback:?}"),
        &["rpc_fallback_sec_24"],
    );
    let fallback_json = serde_json::to_string(&fallback).expect("serialize CreditsRpcFallback");
    assert_redacted(
        "CreditsRpcFallback JSON",
        &fallback_json,
        &["rpc_fallback_sec_24"],
    );

    let credits = CreditsConfig {
        rpc_url: "https://base-mainnet.g.alchemy.com/v2/rpc_key_sec_23".into(),
        usdc_address: "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913".into(),
        collector_address: "0x1111111111111111111111111111111111111111".into(),
        payment_window_minutes: 15,
        scan_interval_secs: 5,
        ttl_days: vec![7, 15, 30],
        chain_id: 8453,
        max_block_chunk: 500,
        payment_tolerance_units: 250_000,
        ignored_transfer_senders: Vec::new(),
        rpc_fallbacks: vec![fallback],
        checkout_order_creations_per_ip: 30,
        checkout_order_window_secs: 600,
        checkout_poll_per_ip_per_min: 240,
    };
    assert_redacted(
        "CreditsConfig",
        &format!("{credits:?}"),
        &["rpc_key_sec_23", "rpc_fallback_sec_24"],
    );
    let credits_json = serde_json::to_string(&credits).expect("serialize CreditsConfig");
    assert_redacted(
        "CreditsConfig JSON",
        &credits_json,
        &["rpc_key_sec_23", "rpc_fallback_sec_24"],
    );

    let server = ServerConfig {
        credits: Some(credits),
        ..ServerConfig::default()
    };
    assert_redacted(
        "ServerConfig",
        &format!("{server:?}"),
        &["rpc_key_sec_23", "rpc_fallback_sec_24"],
    );
    let server_json = serde_json::to_string(&server).expect("serialize ServerConfig");
    assert_redacted(
        "ServerConfig JSON",
        &server_json,
        &["rpc_key_sec_23", "rpc_fallback_sec_24"],
    );
}

#[test]
fn redact_secrets_and_broadcast_scrub_all_proxy_and_url_userinfo_forms() {
    let cases = [
        ("http://user:pass@h:80", "http://[REDACTED]@h:80"),
        ("socks4://onlyuser@h:1080", "socks4://[REDACTED]@h:1080"),
        ("socks5h://u:p@h:1080", "socks5h://[REDACTED]@h:1080"),
        (
            "https://secret_token@rpc.example/v1",
            "https://[REDACTED]@rpc.example/v1",
        ),
    ];

    for (raw_url, expected) in cases {
        assert_eq!(
            redact_secrets(raw_url),
            expected,
            "redact_secrets({raw_url})"
        );

        let row = RecentUsageRow {
            request_id: "req-1".into(),
            trace_id: "trace-1".into(),
            provider_id: ProviderId::new("openai"),
            upstream_model_id: "gpt-4o".into(),
            created_at: "2026-11-30T00:00:00Z".into(),
            error_message: None,
            stop_reason: None,
            compression_techniques: None,
            pii_redacted: None,
            proxy_url: Some(raw_url.into()),
            proxy_status: None,
            request_body_json: Some(serde_json::json!({"prompt": "private"})),
            response_body_json: Some(serde_json::json!({"text": "private"})),
            request_headers: Some(BTreeMap::from([(
                "authorization".into(),
                "Bearer sk-secret".into(),
            )])),
            response_headers: Some(BTreeMap::new()),
            id: UsageId(1),
            total_ms: 42,
            cost_usd: None,
            connect_ms: None,
            ttft_ms: None,
            compression_savings_pct: None,
            prompt_tokens: None,
            completion_tokens: None,
            cached_tokens: None,
            status_code: 200,
            race_total: None,
            race_attempts: None,
            flags: 0,
            endpoint_kind: EndpointKind::Chat,
            api_key_id: None,
            audio_ms: None,
            session_hash: None,
            charged_units: None,
            credits_debited: false,
        };
        let sanitized = redact_for_broadcast(row);
        assert_eq!(sanitized.proxy_url.as_deref(), Some(expected));
        assert!(sanitized.request_body_json.is_none());
        assert!(sanitized.response_body_json.is_none());
        assert!(sanitized.request_headers.is_none());
        assert!(sanitized.response_headers.is_none());
    }
}
