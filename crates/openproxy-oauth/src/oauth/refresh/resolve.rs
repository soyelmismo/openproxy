//! On-demand OAuth token resolution and per-provider expiry checks.

use openproxy_db::secrets::MasterKey;
use openproxy_types::error::{CoreError, Result};

use super::{DbRef, OAuthProviderRegistry, OAuthRefreshParams, TokenRefreshCoordinator};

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
