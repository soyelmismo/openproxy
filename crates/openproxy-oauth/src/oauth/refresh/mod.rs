//! OAuth token refresh coordinator, on-demand token resolution, and background scheduler.

use std::sync::Arc;

use openproxy_adapters::upstream::UpstreamClient;
use openproxy_db::secrets::MasterKey;
use openproxy_types::error::{CoreError, Result};
use openproxy_types::ids::AccountId;

use super::{
    DbRef, OAuthProvider, OAuthProviderEnum, OAuthProviderRegistry, StoreOAuthTokensParams,
    TokenResponse, store_oauth_tokens,
};

pub mod scheduler;
pub use scheduler::*;

pub struct OAuthRefreshParams<'a> {
    pub provider_id: &'a str,
    pub provider: OAuthProviderEnum,
    pub refresh_token: &'a str,
    pub upstream_client: &'a Arc<UpstreamClient>,
    pub account_id: AccountId,
    pub db: DbRef<'a>,
    pub master_key: &'a MasterKey,
    pub force: bool,
}

enum OwnedDbRef {
    Pool(openproxy_db::DbPool),
    Shared(Arc<parking_lot::Mutex<rusqlite::Connection>>),
}

impl OwnedDbRef {
    fn from_ref(db: DbRef<'_>) -> Self {
        match db {
            DbRef::Pool(pool) => Self::Pool(pool.clone()),
            DbRef::Shared(conn) => Self::Shared(Arc::clone(conn)),
        }
    }

    fn as_ref(&self) -> DbRef<'_> {
        match self {
            Self::Pool(pool) => DbRef::Pool(pool),
            Self::Shared(conn) => DbRef::Shared(conn),
        }
    }
}

type AccountMutexKey = i64;
type AccountMutexMap = std::collections::HashMap<AccountMutexKey, Arc<tokio::sync::Mutex<()>>>;

async fn persist_discovered_cli_token(
    db: DbRef<'_>,
    account_id: AccountId,
    master_key: &MasterKey,
    discovered: &crate::account_scanner::DiscoveredAccount,
) -> Result<()> {
    let store_master_key = master_key.clone();
    let disk_access = discovered.access_token.clone();
    let disk_refresh = discovered.refresh_token.clone();
    let disk_expires = discovered.expires_at.clone();
    let disk_spec = discovered.oauth_provider_specific.clone();
    let disk_email = discovered.email.clone();
    db.with_conn_async(move |conn| {
        store_oauth_tokens(
            conn,
            account_id,
            &store_master_key,
            StoreOAuthTokensParams {
                access_token: &disk_access,
                refresh_token: disk_refresh.as_deref(),
                token_type: "Bearer",
                expires_at: disk_expires.as_deref(),
                scope: None,
                provider_specific: disk_spec.as_deref(),
                email: disk_email.as_deref(),
            },
        )
    })
    .await
}

fn discovered_to_token_response(
    discovered: crate::account_scanner::DiscoveredAccount,
) -> TokenResponse {
    TokenResponse {
        access_token: discovered.access_token,
        token_type: "Bearer".to_string(),
        expires_in: None,
        refresh_token: discovered.refresh_token,
        scope: None,
        id_token: None,
    }
}

/// Global coordinator for OAuth token refreshes.
///
/// Serializes concurrent refresh requests per `(provider_id, account_id)`.
/// If multiple requests arrive for the same account, only one performs the
/// upstream refresh; subsequent callers check the database under the lock
/// and return the freshly stored tokens without burning a rotating refresh token.
pub struct TokenRefreshCoordinator {
    account_mutexes: std::sync::Mutex<AccountMutexMap>,
}

impl Default for TokenRefreshCoordinator {
    fn default() -> Self {
        Self::new()
    }
}

impl TokenRefreshCoordinator {
    pub fn new() -> Self {
        Self {
            account_mutexes: std::sync::Mutex::new(std::collections::HashMap::new()),
        }
    }

    /// Access the global coordinator singleton.
    pub fn global() -> &'static Self {
        static COORDINATOR: std::sync::OnceLock<TokenRefreshCoordinator> =
            std::sync::OnceLock::new();
        COORDINATOR.get_or_init(TokenRefreshCoordinator::new)
    }

    fn mutex_for_account(&self, account_id: AccountId) -> Result<Arc<tokio::sync::Mutex<()>>> {
        let mut map = self
            .account_mutexes
            .lock()
            .map_err(|e| CoreError::Internal(format!("account_mutexes lock poisoned: {e}")))?;
        let key = account_id.0;
        if let Some(mutex) = map.get(&key) {
            return Ok(Arc::clone(mutex));
        }
        Ok(Arc::clone(
            map.entry(key)
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        ))
    }

    /// Refresh and persist OAuth tokens inside a detached task so caller
    /// cancellation cannot abort DB persistence after an upstream provider has
    /// rotated a single-use refresh token.
    pub async fn refresh_and_store(&self, params: OAuthRefreshParams<'_>) -> Result<TokenResponse> {
        let mutex = self.mutex_for_account(params.account_id)?;
        let provider_id = params.provider_id.to_owned();
        let provider = params.provider;
        let refresh_token = params.refresh_token.to_owned();
        let upstream_client = Arc::clone(params.upstream_client);
        let account_id = params.account_id;
        let owned_db = OwnedDbRef::from_ref(params.db);
        let master_key = params.master_key.clone();
        let force = params.force;

        tokio::spawn(async move {
            let _guard = mutex.lock().await;
            let db = owned_db.as_ref();
            refresh_and_store_locked(OAuthRefreshParams {
                provider_id: &provider_id,
                provider,
                refresh_token: &refresh_token,
                upstream_client: &upstream_client,
                account_id,
                db,
                master_key: &master_key,
                force,
            })
            .await
        })
        .await
        .map_err(|e| CoreError::Internal(format!("oauth refresh task join failed: {e}")))?
    }
}

async fn refresh_and_store_locked(params: OAuthRefreshParams<'_>) -> Result<TokenResponse> {
    let OAuthRefreshParams {
        provider_id,
        provider,
        refresh_token,
        upstream_client,
        account_id,
        db,
        master_key,
        force,
    } = params;

    // Double-checked locking against the database:
    // Check if another concurrent task already refreshed this account while
    // we waited for the account lock (i.e. DB's latest refresh token differs
    // from the caller's parameter). If so, reuse the freshly stored tokens to
    // avoid burning rotating refresh tokens.
    let check_master_key = master_key.clone();
    let check_provider_id = provider_id.to_owned();
    let check_res = db
        .with_read_conn_async(move |conn| {
            let acc = openproxy_db::accounts::get(conn, account_id, &check_master_key)?;
            let Some(acc) = acc else {
                return Ok(None);
            };
            let access_token =
                openproxy_db::accounts::decrypt_access_token(conn, account_id, &check_master_key)
                    .ok();
            let needs_refresh = pipeline_token_needs_refresh(
                acc.expires_at.as_deref(),
                access_token.as_deref(),
                &check_provider_id,
            );
            let latest_refresh_token =
                openproxy_db::accounts::decrypt_refresh_token(conn, account_id, &check_master_key)
                    .ok()
                    .flatten();
            Ok(Some((
                needs_refresh,
                access_token,
                latest_refresh_token,
                acc,
            )))
        })
        .await?;

    let token_rotated = match &check_res {
        Some((_, _, Some(latest_rt), _)) => !latest_rt.is_empty() && latest_rt != refresh_token,
        _ => false,
    };

    if (token_rotated || (!force && matches!(&check_res, Some((false, Some(_), _, _)))))
        && let Some((_, Some(access_token), maybe_rt, acc)) = &check_res
    {
        tracing::info!(
            account = account_id.0,
            provider = provider_id,
            "oauth refresh: account already refreshed by concurrent caller, reusing current token"
        );
        return Ok(TokenResponse {
            access_token: access_token.clone(),
            token_type: "Bearer".to_string(),
            expires_in: None,
            refresh_token: maybe_rt.clone(),
            scope: acc.oauth_scope.as_ref().map(|s| s.to_string()),
            id_token: None,
        });
    }

    let mut effective_refresh_token = match &check_res {
        Some((_, _, Some(latest_rt), _)) if !latest_rt.is_empty() => latest_rt.clone(),
        _ => refresh_token.to_string(),
    };

    // Check if host CLI (Claude Code, Antigravity) updated tokens on disk
    if let Some((_, access_token_ref, _, acc)) = &check_res
        && let Some(discovered) = crate::account_scanner::check_local_cli_updated_tokens(
            provider_id,
            acc,
            access_token_ref.as_deref(),
            Some(&effective_refresh_token),
        )
    {
        tracing::info!(
            account = account_id.0,
            provider = provider_id,
            "oauth refresh: host CLI on disk has updated tokens for account; syncing to database"
        );
        persist_discovered_cli_token(db, account_id, master_key, &discovered).await?;

        let disk_needs_refresh = pipeline_token_needs_refresh(
            discovered.expires_at.as_deref(),
            Some(discovered.access_token.as_str()),
            provider_id,
        );

        if !force && !disk_needs_refresh {
            tracing::info!(
                account = account_id.0,
                provider = provider_id,
                "oauth refresh: synced token from host CLI is fresh, reusing without upstream call"
            );
            return Ok(discovered_to_token_response(discovered));
        }

        if let Some(rt) = discovered.refresh_token {
            effective_refresh_token = rt;
        }
    }

    let token = match provider
        .refresh_token_with_key(
            &effective_refresh_token,
            upstream_client,
            account_id,
            db,
            Some(master_key),
        )
        .await
    {
        Ok(tok) => tok,
        Err(e) => {
            let err_str = e.to_string();
            let is_invalid_grant = err_str.contains("invalid_grant")
                || err_str.contains("Refresh token not found or invalid")
                || err_str.contains("revoked");

            if is_invalid_grant
                && let Some((_, access_token_ref, _, acc)) = &check_res
                && let Some(discovered) = crate::account_scanner::check_local_cli_updated_tokens(
                    provider_id,
                    acc,
                    access_token_ref.as_deref(),
                    Some(&effective_refresh_token),
                )
                && discovered.refresh_token.as_deref() != Some(&effective_refresh_token)
            {
                tracing::warn!(
                    account = account_id.0,
                    provider = provider_id,
                    "oauth refresh: DB token failed with invalid_grant, but host CLI on disk has newer refresh token; recovering from disk"
                );
                persist_discovered_cli_token(db, account_id, master_key, &discovered).await?;

                if !pipeline_token_needs_refresh(
                    discovered.expires_at.as_deref(),
                    Some(discovered.access_token.as_str()),
                    provider_id,
                ) {
                    return Ok(discovered_to_token_response(discovered));
                }

                if let Some(new_rt) = &discovered.refresh_token {
                    provider
                        .refresh_token_with_key(
                            new_rt,
                            upstream_client,
                            account_id,
                            db,
                            Some(master_key),
                        )
                        .await?
                } else {
                    return Err(e);
                }
            } else {
                return Err(e);
            }
        }
    };

    // The Portal may omit `expires_in` (RFC 6749 makes it optional); its
    // JWT `exp` claim is then the only deadline, and without one the row
    // would read as "fresh forever" to every refresh path.
    let expires_at =
        openproxy_adapters::jwt::expires_at_for_token(token.expires_in, &token.access_token);

    let stored_token = token.clone();
    let store_master_key = master_key.clone();
    let email = provider.email_from_token(&token);
    let store_token = stored_token.clone();
    let store_expires_at = expires_at.clone();
    let store_email = email.clone();
    // A renewal only knows the fields it touched, so the provider decides
    // what to rewrite; the default keeps the stored blob as-is.
    let persist_master_key = master_key.clone();
    let persist_account_id = account_id;
    let persist_db = db;
    let persist_token = stored_token.clone();
    db.with_conn_async(move |conn| {
        store_oauth_tokens(
            conn,
            account_id,
            &store_master_key,
            StoreOAuthTokensParams {
                access_token: &store_token.access_token,
                refresh_token: store_token.refresh_token.as_deref(),
                token_type: &store_token.token_type,
                expires_at: store_expires_at.as_deref(),
                scope: store_token.scope.as_deref(),
                provider_specific: None,
                email: store_email.as_deref(),
            },
        )
    })
    .await?;

    if let Err(e) = provider
        .persist_refreshed_state(
            persist_account_id,
            persist_db,
            &persist_master_key,
            &persist_token,
        )
        .await
    {
        // The renewed tokens are already stored; losing the side write only
        // costs one more cycle, so it must not fail the refresh.
        tracing::warn!(
            account = account_id.0,
            provider = provider_id,
            error = %e,
            "oauth refresh: provider failed to persist refreshed state"
        );
    }

    // Propagate newly refreshed tokens back to host CLI if this account is active locally
    if let Some((_, _, _, acc)) = &check_res {
        crate::account_scanner::sync_to_local_cli_if_active(
            provider_id,
            acc,
            &stored_token.access_token,
            stored_token.refresh_token.as_deref(),
            expires_at.as_deref(),
            email.as_deref(),
        );
    }

    Ok(token)
}

/// Resolve an OAuth access token for an account, refreshing it when
/// `oauth_expires_soon()` fires.
///
/// Each stage takes its own short-lived connection from `db_pool` so no SQLite
/// connection is held across an `.await`.
pub async fn resolve_oauth_token(
    db_pool: &openproxy_db::DbPool,
    account: &crate::accounts::Account,
    provider_id: &str,
    registry: &OAuthProviderRegistry,
    upstream_client: &std::sync::Arc<openproxy_adapters::upstream::UpstreamClient>,
    master_key: &MasterKey,
) -> Result<String> {
    use crate::accounts::{decrypt_access_token, decrypt_refresh_token};

    let pool_clone = db_pool.clone();
    let master_key_clone = master_key.clone();
    let account_id = account.id;

    let access_token = tokio::task::spawn_blocking(move || {
        let conn = pool_clone
            .try_reader_for(std::time::Duration::from_secs(5))
            .ok_or_else(|| CoreError::Internal("reader lock timeout".into()))?;
        decrypt_access_token(&conn, account_id, &master_key_clone)
    })
    .await
    .map_err(|e| CoreError::Internal(format!("spawn failed: {e}")))??;

    if !oauth_expires_soon(account, provider_id) {
        return Ok(access_token);
    }

    let pool_clone2 = db_pool.clone();
    let master_key_clone2 = master_key.clone();
    let refresh_token = tokio::task::spawn_blocking(move || {
        let conn = pool_clone2
            .try_reader_for(std::time::Duration::from_secs(5))
            .ok_or_else(|| CoreError::Internal("reader lock timeout".into()))?;
        decrypt_refresh_token(&conn, account_id, &master_key_clone2)
    })
    .await
    .map_err(|e| CoreError::Internal(format!("spawn failed: {e}")))?
    .map_err(|e| CoreError::Internal(format!("decrypt refresh token failed: {e}")))?;

    let Some(refresh_token) = refresh_token else {
        // No renewal grant exists for this account (permanent session tokens
        // like Devin's, or a row that lost its refresh token). The recorded
        // deadline is unverifiable locally, so hand back the access token and
        // let the upstream arbitrate — the same verdict the pipeline's
        // `resolve_oauth_refresh` reaches.
        tracing::debug!(
            account = account.id.0,
            provider = provider_id,
            "oauth token past recorded expiry but no refresh token stored; \
             using access token as-is"
        );
        return Ok(access_token);
    };

    let provider = registry.get(provider_id).ok_or_else(|| {
        CoreError::Auth(format!("no OAuth provider registered for '{provider_id}'"))
    })?;

    tracing::info!(
        account = account.id.0,
        provider = provider_id,
        "oauth on-demand refresh: refreshing expiring token"
    );

    let token = TokenRefreshCoordinator::global()
        .refresh_and_store(OAuthRefreshParams {
            provider_id,
            provider,
            refresh_token: refresh_token.as_str(),
            upstream_client,
            account_id: account.id,
            db: DbRef::Pool(db_pool),
            master_key,
            force: false,
        })
        .await?;

    tracing::info!(
        account = account.id.0,
        provider = provider_id,
        "oauth on-demand refresh: token refreshed successfully"
    );

    Ok(token.access_token)
}

/// Lighter check than [`resolve_oauth_token`] for the pipeline's custom-provider
/// path, which only needs the expiry comparison.
///
/// When the row has no `expires_at`, the access token's own `exp` claim decides.
/// Portals that omit `expires_in` from the token response (RFC 6749 makes it
/// optional) would otherwise leave the account looking fresh forever, so the
/// token would never be renewed before it lapsed.
pub fn pipeline_token_needs_refresh(
    db_expires_at: Option<&str>,
    access_token: Option<&str>,
    provider_id: &str,
) -> bool {
    let expires_at = db_expires_at
        .and_then(|ts| openproxy_types::timestamp::parse_timestamp(ts).ok())
        .map(|dt| dt.with_timezone(&chrono::Utc))
        .or_else(|| access_token.and_then(openproxy_adapters::jwt::exp_timestamp));
    let Some(expires_at) = expires_at else {
        // No deadline anywhere: nothing can call the token stale.
        return false;
    };
    let lead = refresh_lead_seconds(provider_id);
    let threshold = chrono::Utc::now() + chrono::Duration::seconds(lead as i64);
    expires_at <= threshold
}

// =====================================================================
// Per-provider refresh lead times
// =====================================================================

/// Returns the refresh lead time in seconds for a given provider.
pub fn refresh_lead_seconds(provider_id: &str) -> u64 {
    let adapters = openproxy_adapters::adapters::builtin_adapters();
    if let Some(adapter) = adapters.iter().find(|a| a.id().as_str() == provider_id)
        && let Some(lead) = adapter.metadata().oauth_refresh_lead_seconds
    {
        return lead;
    }
    900 // 15 minutes default
}

/// Returns the refresh lead time in seconds for a given provider.
pub fn oauth_expires_soon(account: &crate::accounts::Account, provider_id: &str) -> bool {
    let Some(expires_at) = &account.expires_at else {
        return false;
    };

    let Ok(expires_at) = openproxy_types::timestamp::parse_timestamp(expires_at) else {
        return false;
    };
    let expires_at = expires_at.with_timezone(&chrono::Utc);
    let lead = refresh_lead_seconds(provider_id);
    let threshold = chrono::Utc::now() + chrono::Duration::seconds(lead as i64);

    expires_at <= threshold
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mutex_for_account_serializes_same_account_id_regardless_of_provider_alias() {
        let coordinator = TokenRefreshCoordinator::new();
        let m1 = coordinator.mutex_for_account(AccountId(42)).unwrap();
        let m2 = coordinator.mutex_for_account(AccountId(42)).unwrap();
        let m_other = coordinator.mutex_for_account(AccountId(43)).unwrap();

        assert!(
            Arc::ptr_eq(&m1, &m2),
            "same AccountId must share a single refresh mutex"
        );
        assert!(
            !Arc::ptr_eq(&m1, &m_other),
            "distinct AccountIds must get independent refresh mutexes"
        );
    }

    #[tokio::test]
    async fn persist_discovered_cli_token_encrypts_in_sqlite_and_maps_token_response() {
        let conn = openproxy_db::testing::open_in_memory();
        conn.execute(
            "INSERT OR IGNORE INTO providers (id, name, base_url, auth_type, format)              VALUES ('claude-code', 'Claude Code', 'https://api.anthropic.com', 'oauth', 'anthropic')",
            [],
        )
        .unwrap();

        let master_key = openproxy_db::secrets::MasterKey::generate().unwrap();
        let account_id = openproxy_db::accounts::create(
            &conn,
            &openproxy_types::ids::ProviderId::new("claude-code"),
            None,
            &master_key,
            Some("cli-sync-test"),
            0,
            None,
        )
        .unwrap();
        let shared = Arc::new(parking_lot::Mutex::new(conn));

        let discovered = crate::account_scanner::DiscoveredAccount {
            provider_id: "claude-code".to_string(),
            label: "claude-code@alice@example.com".to_string(),
            access_token: "sk-ant-fresh-from-disk".to_string(),
            refresh_token: Some("rt-fresh-from-disk".to_string()),
            email: Some("alice@example.com".to_string()),
            source_path: std::path::PathBuf::from("/tmp/.credentials.json"),
            oauth_provider_specific: Some(r#"{"account_uuid":"acc-7"}"#.to_string()),
            expires_at: Some("2099-01-01T00:00:00Z".to_string()),
        };

        persist_discovered_cli_token(DbRef::Shared(&shared), account_id, &master_key, &discovered)
            .await
            .expect("persist discovered token");

        {
            let guard = shared.lock();
            let stored_at =
                openproxy_db::accounts::decrypt_access_token(&guard, account_id, &master_key)
                    .expect("decrypt access_token");
            let stored_rt =
                openproxy_db::accounts::decrypt_refresh_token(&guard, account_id, &master_key)
                    .expect("decrypt refresh_token");
            let acc = openproxy_db::accounts::get(&guard, account_id, &master_key)
                .expect("get account")
                .expect("account exists");

            assert_eq!(stored_at, "sk-ant-fresh-from-disk");
            assert_eq!(stored_rt.as_deref(), Some("rt-fresh-from-disk"));
            assert_eq!(acc.email.as_deref(), Some("alice@example.com"));
            assert_eq!(acc.expires_at.as_deref(), Some("2099-01-01T00:00:00Z"));
        }

        let resp = discovered_to_token_response(discovered);
        assert_eq!(resp.access_token, "sk-ant-fresh-from-disk");
        assert_eq!(resp.refresh_token.as_deref(), Some("rt-fresh-from-disk"));
        assert_eq!(resp.token_type, "Bearer");
        assert_eq!(resp.expires_in, None);
        assert_eq!(resp.scope, None);
        assert_eq!(resp.id_token, None);
    }

    #[tokio::test]
    async fn refresh_and_store_persists_rotated_tokens_even_if_caller_is_cancelled() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let conn = openproxy_db::testing::open_in_memory();
        conn.execute(
            "INSERT OR IGNORE INTO providers (id, name, base_url, auth_type, format)              VALUES ('codex', 'Codex', 'https://auth.openai.com', 'oauth', 'openai')",
            [],
        )
        .unwrap();

        let master_key = openproxy_db::secrets::MasterKey::generate().unwrap();
        let account_id = openproxy_db::accounts::create(
            &conn,
            &openproxy_types::ids::ProviderId::new("codex"),
            None,
            &master_key,
            Some("cancel-safe-test"),
            0,
            None,
        )
        .unwrap();
        store_oauth_tokens(
            &conn,
            account_id,
            &master_key,
            StoreOAuthTokensParams {
                access_token: "at-stale",
                refresh_token: Some("rt-single-use-v1"),
                token_type: "Bearer",
                expires_at: Some("2000-01-01T00:00:00Z"),
                scope: None,
                provider_specific: None,
                email: None,
            },
        )
        .unwrap();
        let shared = Arc::new(parking_lot::Mutex::new(conn));

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind local mock");
        let addr = listener.local_addr().expect("local_addr");
        let (req_seen_tx, req_seen_rx) = tokio::sync::oneshot::channel::<()>();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();

        tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf).await;
                let _ = req_seen_tx.send(());
                let _ = release_rx.await;
                let body = r#"{"access_token":"at-rotated-v2","refresh_token":"rt-rotated-v2","token_type":"Bearer","expires_in":3600}"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });

        let provider = OAuthProviderEnum::Codex(
            crate::oauth::codex::CodexOAuthProvider::with_base_url(format!("http://{addr}")),
        );
        let upstream = UpstreamClient::new();
        let coordinator = TokenRefreshCoordinator::new();

        {
            let mut fut = Box::pin(coordinator.refresh_and_store(OAuthRefreshParams {
                provider_id: "codex",
                provider,
                refresh_token: "rt-single-use-v1",
                upstream_client: &upstream,
                account_id,
                db: DbRef::Shared(&shared),
                master_key: &master_key,
                force: false,
            }));

            tokio::select! {
                res = &mut fut => panic!("refresh finished before server released response: {res:?}"),
                _ = req_seen_rx => {
                    // Drop caller future while upstream refresh is in flight.
                }
            }
        }

        // Now let the upstream return the rotated refresh token.
        let _ = release_tx.send(());

        // Poll DB until the detached task completes persistence.
        let mut persisted_rt = None;
        let mut persisted_at = String::new();
        for _ in 0..100 {
            {
                let guard = shared.lock();
                persisted_at =
                    openproxy_db::accounts::decrypt_access_token(&guard, account_id, &master_key)
                        .unwrap();
                persisted_rt =
                    openproxy_db::accounts::decrypt_refresh_token(&guard, account_id, &master_key)
                        .unwrap();
            }
            if persisted_rt.as_deref() == Some("rt-rotated-v2") {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }

        assert_eq!(persisted_at, "at-rotated-v2");
        assert_eq!(persisted_rt.as_deref(), Some("rt-rotated-v2"));
    }
}
