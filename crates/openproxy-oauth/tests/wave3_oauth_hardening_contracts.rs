//! Wave 3 adversarial integration & contract tests for `openproxy-oauth`.
//!
//! Exercises public APIs only:
//! 1. Device-flow ticket TTL clamping and single-use invariants under extreme `expires_in`.
//! 2. RFC 8628 device-token polling contract on `NousOAuthProvider`.
//! 3. Cancellation-safe token rotation in `TokenRefreshCoordinator`, explicit `MasterKey`
//!    decryption in Kiro profile metadata, and `OAuthProviderRegistry` PKCE/state contracts.

use std::sync::Arc;
use std::time::Duration;

use openproxy_adapters::upstream::UpstreamClient;
use openproxy_db::secrets::MasterKey;
use openproxy_oauth::oauth::codex::CodexOAuthProvider;
use openproxy_oauth::oauth::kiro::{DEFAULT_REGION, KiroProviderMeta, read_profile_meta_with_key};
use openproxy_oauth::oauth::nous::NousOAuthProvider;
use openproxy_oauth::oauth::tickets::{TicketStatus, create_ticket, lookup_active, mark_consumed};
use openproxy_oauth::oauth::{
    DbRef, DeviceAuthorizationResponse, OAuthProvider, OAuthProviderEnum, OAuthProviderRegistry,
    OAuthRefreshParams, StoreOAuthTokensParams, TokenRefreshCoordinator, store_oauth_tokens,
};
use openproxy_types::error::CoreError;
use openproxy_types::ids::ProviderId;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn fresh_migrated_db() -> TestResult<rusqlite::Connection> {
    let mut conn = rusqlite::Connection::open_in_memory()?;
    openproxy_db::migrations::run(&mut conn)?;
    Ok(conn)
}

async fn serve_http_once(status_line: &'static str, body: &'static str) -> TestResult<String> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            let mut buf = [0u8; 2048];
            let _ = stream.read(&mut buf).await;
            let resp = format!(
                "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes()).await;
            let _ = stream.shutdown().await;
        }
    });
    Ok(format!("http://{addr}"))
}

#[test]
fn tickets_clamp_extreme_expires_in_without_panic_and_enforce_single_use() -> TestResult {
    const HARD_TTL_SECS: i64 = 600;

    let conn = fresh_migrated_db()?;
    let mk = MasterKey::generate()?;

    // expires_in = Some(0) must not panic and must immediately classify as Expired.
    let zero_dar = DeviceAuthorizationResponse {
        device_code: "DEV-ZERO".into(),
        user_code: "USER-ZERO".into(),
        verification_uri: "https://example.com/device".into(),
        verification_uri_complete: None,
        expires_in: Some(0),
        interval: Some(5),
    };
    let zero_id = create_ticket(&conn, &mk, "kiro", &zero_dar)?;
    assert!(zero_id > 0);
    assert!(matches!(
        lookup_active(&conn, &mk, "DEV-ZERO")?,
        TicketStatus::Expired
    ));

    // Extreme upper-bound and wrapping u64 values must clamp to HARD_TTL_SECS without panicking.
    let extremes = [i64::MAX as u64, (i64::MAX as u64).wrapping_add(1), u64::MAX];
    for (idx, expires_in) in extremes.into_iter().enumerate() {
        let code = format!("DEV-EXTREME-{idx}");
        let dar = DeviceAuthorizationResponse {
            device_code: code.clone(),
            user_code: format!("USER-EXT-{idx}"),
            verification_uri: "https://example.com/device".into(),
            verification_uri_complete: None,
            expires_in: Some(expires_in),
            interval: Some(5),
        };
        let row_id = create_ticket(&conn, &mk, "kiro", &dar)?;
        assert!(row_id > 0);

        let TicketStatus::Active(ticket) = lookup_active(&conn, &mk, &code)? else {
            return Err(format!("expected Active ticket for expires_in={expires_in}").into());
        };
        let dt = openproxy_types::timestamp::parse_timestamp(&ticket.expires_at)?
            .with_timezone(&chrono::Utc);
        let ttl = (dt - chrono::Utc::now()).num_seconds();
        assert!(
            (0..=HARD_TTL_SECS + 2).contains(&ttl),
            "expires_in={expires_in} must clamp to 0..={HARD_TTL_SECS}, got {ttl}"
        );

        assert_eq!(mark_consumed(&conn, &code)?, row_id);
        assert!(matches!(
            mark_consumed(&conn, &code),
            Err(CoreError::NotFound { .. })
        ));
        assert!(matches!(
            lookup_active(&conn, &mk, &code)?,
            TicketStatus::Consumed
        ));
    }
    Ok(())
}

#[tokio::test]
async fn nous_poll_device_token_rfc8628_contract() -> TestResult {
    let client = UpstreamClient::new();

    for (status, body, code) in [
        (
            "400 Bad Request",
            r#"{"error":"authorization_pending"}"#,
            "dev-pending",
        ),
        ("400 Bad Request", r#"{"error":"slow_down"}"#, "dev-slow"),
        ("428 Precondition Required", r"{}", "dev-428"),
    ] {
        let base = serve_http_once(status, body).await?;
        let res = NousOAuthProvider::with_base_url(base)
            .poll_device_token(code, &client)
            .await?;
        assert!(res.is_none(), "expected Ok(None) for {code}");
    }

    for (err_code, body, code) in [
        (
            "access_denied",
            r#"{"error":"access_denied"}"#,
            "dev-denied",
        ),
        (
            "expired_token",
            r#"{"error":"expired_token"}"#,
            "dev-expired",
        ),
    ] {
        let base = serve_http_once("400 Bad Request", body).await?;
        let outcome = NousOAuthProvider::with_base_url(base)
            .poll_device_token(code, &client)
            .await;
        assert!(
            matches!(outcome, Err(CoreError::Validation(ref m)) if m.contains(err_code)),
            "expected Validation error containing {err_code}, got {outcome:?}"
        );
    }

    let ok_body = r#"{"access_token":"nous-at","refresh_token":"nous-rt","token_type":"Bearer","expires_in":3600}"#;
    let base_ok = serve_http_once("200 OK", ok_body).await?;
    let Some(token) = NousOAuthProvider::with_base_url(base_ok)
        .poll_device_token("dev-ok", &client)
        .await?
    else {
        return Err("expected Some(TokenResponse) on 200 OK".into());
    };
    assert_eq!(token.access_token, "nous-at");
    assert_eq!(token.refresh_token.as_deref(), Some("nous-rt"));
    Ok(())
}

#[tokio::test]
async fn token_refresh_coordinator_persists_rotated_token_after_caller_cancel() -> TestResult {
    let conn = fresh_migrated_db()?;
    conn.execute(
        "INSERT OR IGNORE INTO providers (id, name, base_url, auth_type, format) \
         VALUES ('codex', 'Codex', 'https://auth.openai.com', 'oauth', 'openai')",
        [],
    )?;
    let master_key = MasterKey::generate()?;
    let account_id = openproxy_db::accounts::create(
        &conn,
        &ProviderId::new("codex"),
        None,
        &master_key,
        Some("wave3-cancel-contract"),
        0,
        None,
    )?;
    store_oauth_tokens(
        &conn,
        account_id,
        &master_key,
        StoreOAuthTokensParams {
            access_token: "at-initial",
            refresh_token: Some("rt-single-use-1"),
            token_type: "Bearer",
            expires_at: Some("2000-01-01T00:00:00Z"),
            scope: None,
            provider_specific: None,
            email: None,
        },
    )?;
    let shared = Arc::new(parking_lot::Mutex::new(conn));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let (seen_tx, seen_rx) = tokio::sync::oneshot::channel::<()>();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();

    tokio::spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            let mut buf = [0u8; 2048];
            let _ = stream.read(&mut buf).await;
            let _ = seen_tx.send(());
            let _ = release_rx.await;
            let body = r#"{"access_token":"at-rotated-2","refresh_token":"rt-rotated-2","token_type":"Bearer","expires_in":3600}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes()).await;
            let _ = stream.shutdown().await;
        }
    });

    let provider =
        OAuthProviderEnum::Codex(CodexOAuthProvider::with_base_url(format!("http://{addr}")));
    let upstream = UpstreamClient::new();
    let coordinator = TokenRefreshCoordinator::new();

    {
        let mut fut = Box::pin(coordinator.refresh_and_store(OAuthRefreshParams {
            provider_id: "codex",
            provider,
            refresh_token: "rt-single-use-1",
            upstream_client: &upstream,
            account_id,
            db: DbRef::Shared(&shared),
            master_key: &master_key,
            force: false,
        }));
        tokio::select! {
            res = &mut fut => return Err(format!("refresh ended before release: {res:?}").into()),
            _ = seen_rx => {}
        }
    }

    let _ = release_tx.send(());

    let mut persisted_at = String::new();
    let mut persisted_rt = None;
    for _ in 0..100 {
        {
            let guard = shared.lock();
            persisted_at =
                openproxy_db::accounts::decrypt_access_token(&guard, account_id, &master_key)?;
            persisted_rt =
                openproxy_db::accounts::decrypt_refresh_token(&guard, account_id, &master_key)?;
        }
        if persisted_rt.as_deref() == Some("rt-rotated-2") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    assert_eq!(persisted_at, "at-rotated-2");
    assert_eq!(persisted_rt.as_deref(), Some("rt-rotated-2"));
    Ok(())
}

#[test]
fn kiro_profile_meta_explicit_master_key_roundtrip_and_fail_closed() -> TestResult {
    let conn = fresh_migrated_db()?;
    conn.execute(
        "INSERT OR IGNORE INTO providers (id, name, base_url, auth_type, format) \
         VALUES ('kiro', 'Kiro', 'https://oidc.us-east-1.amazonaws.com', 'oauth', 'openai')",
        [],
    )?;
    let explicit_key = MasterKey::generate()?;
    let wrong_key = MasterKey::generate()?;
    let account_id = openproxy_db::accounts::create(
        &conn,
        &ProviderId::new("kiro"),
        None,
        &explicit_key,
        Some("kiro-file-key"),
        0,
        None,
    )?;

    let meta = KiroProviderMeta {
        client_id: "cid-explicit".into(),
        client_secret: "csec-explicit".into(),
        profile_arn: None,
        region: "us-west-2.attacker.invalid#".into(),
        auth_method: Some("oidc".into()),
    };
    let sealed = openproxy_db::accounts::oauth::encrypt_oauth_provider_specific(
        &serde_json::to_string(&meta)?,
        &explicit_key,
    )?;
    conn.execute(
        "UPDATE accounts SET oauth_provider_specific = ?1 WHERE id = ?2",
        rusqlite::params![sealed, account_id.0],
    )?;

    let Some(loaded) = read_profile_meta_with_key(&conn, account_id, Some(&explicit_key))? else {
        return Err("expected KiroProviderMeta with explicit key".into());
    };
    assert_eq!(loaded.client_id, "cid-explicit");
    assert_eq!(loaded.client_secret, "csec-explicit");
    assert_eq!(loaded.region, DEFAULT_REGION);

    let Some(failed_closed) = read_profile_meta_with_key(&conn, account_id, Some(&wrong_key))?
    else {
        return Err("expected default KiroProviderMeta on wrong key".into());
    };
    assert!(failed_closed.client_id.is_empty());
    assert!(failed_closed.client_secret.is_empty());
    Ok(())
}

#[tokio::test]
async fn registry_builtin_aliases_and_pkce_state_entropy_contract() -> TestResult {
    let reg = OAuthProviderRegistry::builtin();
    for (alias, canonical) in [
        ("claude", "claude-code"),
        ("nous", "nous-research"),
        ("zcode", "zai"),
        ("antigravity-cli", "antigravity"),
    ] {
        let Some(p) = reg.get(alias) else {
            return Err(format!("missing builtin alias '{alias}'").into());
        };
        assert_eq!(p.name(), canonical);
    }

    let Some(claude) = reg.get("claude-code") else {
        return Err("missing claude-code provider".into());
    };
    let (_, v1, _, s1) = claude.build_auth_url("http://127.0.0.1:8787/cb").await?;
    let (_, v2, _, s2) = claude.build_auth_url("http://127.0.0.1:8787/cb").await?;
    assert!(v1.len() >= 43 && v2.len() >= 43);
    assert_ne!(v1, v2, "PKCE code_verifier must be unique per request");
    assert!(!s1.is_empty() && !s2.is_empty());
    assert_ne!(s1, s2, "CSRF state must be unique per request");
    Ok(())
}
