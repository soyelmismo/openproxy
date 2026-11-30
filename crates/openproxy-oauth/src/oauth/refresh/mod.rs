//! OAuth token refresh coordinator, on-demand token resolution, and background scheduler.

use std::sync::Arc;
use std::time::{Duration, Instant};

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
mod resolve;
pub use resolve::{
    oauth_expires_soon, pipeline_token_needs_refresh, refresh_lead_seconds, resolve_oauth_token,
};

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

struct OwnedRefreshParams {
    provider_id: String,
    provider: OAuthProviderEnum,
    refresh_token: String,
    upstream_client: Arc<UpstreamClient>,
    account_id: AccountId,
    db: OwnedDbRef,
    master_key: Arc<MasterKey>,
    force: bool,
}

type AccountMutexKey = i64;
type AccountMutexMap = std::collections::HashMap<AccountMutexKey, Arc<tokio::sync::Mutex<()>>>;

/// Minimum interval between amortized idle-mutex sweeps in `TokenRefreshCoordinator`.
const MUTEX_PRUNE_INTERVAL: Duration = Duration::from_secs(60);

struct AccountMutexState {
    map: AccountMutexMap,
    last_prune: Instant,
}

impl AccountMutexState {
    fn new() -> Self {
        Self {
            map: std::collections::HashMap::new(),
            last_prune: Instant::now(),
        }
    }

    fn prune_idle(&mut self) {
        self.map.retain(|_, mutex| Arc::strong_count(mutex) > 1);
        let len = self.map.len();
        if self.map.capacity() > len.saturating_mul(4) {
            self.map.shrink_to_fit();
        }
        self.last_prune = Instant::now();
    }
}

async fn persist_discovered_cli_token(
    db: DbRef<'_>,
    account_id: AccountId,
    master_key: &Arc<MasterKey>,
    discovered: &crate::account_scanner::DiscoveredAccount,
) -> Result<()> {
    let store_master_key = Arc::clone(master_key);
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
    account_mutexes: parking_lot::Mutex<AccountMutexState>,
}

impl Default for TokenRefreshCoordinator {
    fn default() -> Self {
        Self::new()
    }
}

impl TokenRefreshCoordinator {
    pub fn new() -> Self {
        Self {
            account_mutexes: parking_lot::Mutex::new(AccountMutexState::new()),
        }
    }

    /// Access the global coordinator singleton.
    pub fn global() -> &'static Self {
        static COORDINATOR: std::sync::OnceLock<TokenRefreshCoordinator> =
            std::sync::OnceLock::new();
        COORDINATOR.get_or_init(TokenRefreshCoordinator::new)
    }

    /// Remove idle per-account mutexes (`Arc::strong_count == 1`) and shrink
    /// the backing map when capacity greatly exceeds live entries.
    pub fn prune_idle(&self) {
        let mut state = self.account_mutexes.lock();
        state.prune_idle();
    }

    fn mutex_for_account(&self, account_id: AccountId) -> Arc<tokio::sync::Mutex<()>> {
        let mut state = self.account_mutexes.lock();
        if !state.map.is_empty() && state.last_prune.elapsed() >= MUTEX_PRUNE_INTERVAL {
            state.prune_idle();
        }
        let key = account_id.0;
        if let Some(mutex) = state.map.get(&key) {
            return Arc::clone(mutex);
        }
        Arc::clone(
            state
                .map
                .entry(key)
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(()))),
        )
    }

    /// Refresh and persist OAuth tokens inside a detached task so caller
    /// cancellation cannot abort DB persistence after an upstream provider has
    /// rotated a single-use refresh token.
    pub async fn refresh_and_store(&self, params: OAuthRefreshParams<'_>) -> Result<TokenResponse> {
        let mutex = self.mutex_for_account(params.account_id);
        let owned = OwnedRefreshParams {
            provider_id: params.provider_id.to_owned(),
            provider: params.provider,
            refresh_token: params.refresh_token.to_owned(),
            upstream_client: Arc::clone(params.upstream_client),
            account_id: params.account_id,
            db: OwnedDbRef::from_ref(params.db),
            master_key: Arc::new(params.master_key.clone()),
            force: params.force,
        };

        tokio::spawn(async move {
            let _guard = mutex.lock().await;
            refresh_and_store_locked(owned).await
        })
        .await
        .map_err(|e| CoreError::Internal(format!("oauth refresh task join failed: {e}")))?
    }
}

async fn refresh_and_store_locked(params: OwnedRefreshParams) -> Result<TokenResponse> {
    let OwnedRefreshParams {
        provider_id,
        provider,
        refresh_token,
        upstream_client,
        account_id,
        db: owned_db,
        master_key,
        force,
    } = params;
    let db = owned_db.as_ref();

    // Double-checked locking against the database:
    // Check if another concurrent task already refreshed this account while
    // we waited for the account lock (i.e. DB's latest refresh token differs
    // from the caller's parameter). If so, reuse the freshly stored tokens to
    // avoid burning rotating refresh tokens.
    let check_master_key = Arc::clone(&master_key);
    let check_provider_id = provider_id.clone();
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

    let (acc_and_access, mut effective_refresh_token) = match check_res {
        Some((needs_refresh, access_token, maybe_rt, acc)) => {
            let token_rotated = maybe_rt
                .as_deref()
                .is_some_and(|latest_rt| !latest_rt.is_empty() && latest_rt != refresh_token);

            if (token_rotated || (!force && !needs_refresh))
                && let Some(access_token) = access_token
            {
                tracing::info!(
                    account = account_id.0,
                    provider = provider_id.as_str(),
                    "oauth refresh: account already refreshed by concurrent caller, reusing current token"
                );
                return Ok(TokenResponse {
                    access_token,
                    token_type: "Bearer".to_string(),
                    expires_in: None,
                    refresh_token: maybe_rt,
                    scope: acc.oauth_scope.map(String::from),
                    id_token: None,
                });
            }

            let effective_rt = match maybe_rt {
                Some(latest_rt) if !latest_rt.is_empty() => latest_rt,
                _ => refresh_token,
            };
            (Some((acc, access_token)), effective_rt)
        }
        None => (None, refresh_token),
    };

    // Check if host CLI (Claude Code, Antigravity) updated tokens on disk
    if let Some((acc, access_token_ref)) = &acc_and_access
        && let Some(discovered) = check_local_cli_updated_tokens_async(
            &provider_id,
            acc,
            access_token_ref.as_deref(),
            Some(&effective_refresh_token),
        )
        .await
    {
        tracing::info!(
            account = account_id.0,
            provider = provider_id.as_str(),
            "oauth refresh: host CLI on disk has updated tokens for account; syncing to database"
        );
        persist_discovered_cli_token(db, account_id, &master_key, &discovered).await?;

        let disk_needs_refresh = pipeline_token_needs_refresh(
            discovered.expires_at.as_deref(),
            Some(discovered.access_token.as_str()),
            &provider_id,
        );

        if !force && !disk_needs_refresh {
            tracing::info!(
                account = account_id.0,
                provider = provider_id.as_str(),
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
            &upstream_client,
            account_id,
            db,
            Some(master_key.as_ref()),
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
                && let Some((acc, access_token_ref)) = &acc_and_access
                && let Some(discovered) = check_local_cli_updated_tokens_async(
                    &provider_id,
                    acc,
                    access_token_ref.as_deref(),
                    Some(&effective_refresh_token),
                )
                .await
                && discovered.refresh_token.as_deref() != Some(&effective_refresh_token)
            {
                tracing::warn!(
                    account = account_id.0,
                    provider = provider_id.as_str(),
                    "oauth refresh: DB token failed with invalid_grant, but host CLI on disk has newer refresh token; recovering from disk"
                );
                persist_discovered_cli_token(db, account_id, &master_key, &discovered).await?;

                if !pipeline_token_needs_refresh(
                    discovered.expires_at.as_deref(),
                    Some(discovered.access_token.as_str()),
                    &provider_id,
                ) {
                    return Ok(discovered_to_token_response(discovered));
                }

                if let Some(new_rt) = &discovered.refresh_token {
                    provider
                        .refresh_token_with_key(
                            new_rt,
                            &upstream_client,
                            account_id,
                            db,
                            Some(master_key.as_ref()),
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
    let email = provider.email_from_token(&token);

    let store_master_key = Arc::clone(&master_key);
    let store_token = token.clone();
    let store_expires_at = expires_at.clone();
    let store_email = email.clone();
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

    // A renewal only knows the fields it touched, so the provider decides
    // what to rewrite; the default keeps the stored blob as-is.
    if let Err(e) = provider
        .persist_refreshed_state(account_id, db, master_key.as_ref(), &token)
        .await
    {
        // The renewed tokens are already stored; losing the side write only
        // costs one more cycle, so it must not fail the refresh.
        tracing::warn!(
            account = account_id.0,
            provider = provider_id.as_str(),
            error = %e,
            "oauth refresh: provider failed to persist refreshed state"
        );
    }

    // Propagate newly refreshed tokens back to host CLI if this account is active locally
    if let Some((acc, _)) = &acc_and_access {
        sync_to_local_cli_if_active_async(
            &provider_id,
            acc,
            &token.access_token,
            token.refresh_token.as_deref(),
            expires_at.as_deref(),
            email.as_deref(),
        )
        .await;
    }

    Ok(token)
}

#[inline]
fn supports_local_cli_sync(provider_id: &str) -> bool {
    matches!(provider_id, "claude-code" | "claude" | "antigravity")
}

async fn check_local_cli_updated_tokens_async(
    provider_id: &str,
    acc: &crate::accounts::Account,
    db_access_token: Option<&str>,
    db_refresh_token: Option<&str>,
) -> Option<crate::account_scanner::DiscoveredAccount> {
    if !supports_local_cli_sync(provider_id) {
        return None;
    }
    let provider_id = provider_id.to_string();
    let acc = acc.clone();
    let db_access_token = db_access_token.map(str::to_string);
    let db_refresh_token = db_refresh_token.map(str::to_string);
    tokio::task::spawn_blocking(move || {
        crate::account_scanner::check_local_cli_updated_tokens(
            &provider_id,
            &acc,
            db_access_token.as_deref(),
            db_refresh_token.as_deref(),
        )
    })
    .await
    .ok()
    .flatten()
}

async fn sync_to_local_cli_if_active_async(
    provider_id: &str,
    acc: &crate::accounts::Account,
    access_token: &str,
    refresh_token: Option<&str>,
    expires_at: Option<&str>,
    email: Option<&str>,
) {
    if !supports_local_cli_sync(provider_id) {
        return;
    }
    let provider_id = provider_id.to_string();
    let acc = acc.clone();
    let access_token = access_token.to_string();
    let refresh_token = refresh_token.map(str::to_string);
    let expires_at = expires_at.map(str::to_string);
    let email = email.map(str::to_string);
    let _ = tokio::task::spawn_blocking(move || {
        crate::account_scanner::sync_to_local_cli_if_active(
            &provider_id,
            &acc,
            &access_token,
            refresh_token.as_deref(),
            expires_at.as_deref(),
            email.as_deref(),
        );
    })
    .await;
}

#[cfg(test)]
#[path = "../../../tests/unit/oauth__refresh__tests.rs"]
mod tests;
