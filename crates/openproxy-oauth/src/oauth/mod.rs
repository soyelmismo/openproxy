//! Generic OAuth 2.0 infrastructure for providers: the [`OAuthFlow`] enum, the
//! [`OAuthProvider`] trait, encrypted token storage (delegated to `accounts`), and
//! a background refresh scheduler for expiring tokens.

use crate::error::{CoreError, Result};
use crate::ids::AccountId;
use openproxy_adapters::upstream::UpstreamClient;
use openproxy_db::secrets::MasterKey;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

pub use crate::accounts::{
    StoreOAuthTokensParams, decrypt_access_token, decrypt_refresh_token,
    list_expiring_oauth_accounts, store_oauth_tokens,
};

pub(crate) fn map_upstream_err(
    e: openproxy_adapters::upstream::UpstreamError,
    ctx: &str,
) -> CoreError {
    if matches!(e, openproxy_adapters::upstream::UpstreamError::Cancel) {
        CoreError::Cancelled(openproxy_types::CancelReason::ClientDisconnected)
    } else {
        CoreError::UpstreamConnection(format!("{ctx}: {e}"))
    }
}

pub mod antigravity;
pub mod claude_code;
pub mod cline;
pub mod codebuddy;
pub mod codex;
pub mod devin;
pub mod eac;
pub mod generic;
pub mod kiro;
pub mod minimax;
pub mod nous;
pub mod river;
pub mod tickets;
pub mod util;
pub mod zai;

pub use util::*;

/// Execute an upstream HTTP request with [`TimeoutProfile::OAuth`] and read the full response body.
///
/// Returns the HTTP status code and body bytes, mapping transport errors and body read errors
/// through [`map_upstream_err`] with the specified `op_name`.
pub async fn call_oauth(
    upstream_client: &Arc<UpstreamClient>,
    req: openproxy_adapters::upstream::UpstreamRequest,
    op_name: &str,
) -> Result<(http::StatusCode, bytes::Bytes)> {
    let cancel = openproxy_adapters::upstream::CancellationToken::new();
    let response = upstream_client
        .call(
            req,
            openproxy_adapters::upstream::TimeoutProfile::OAuth,
            cancel,
        )
        .await
        .map_err(|e| map_upstream_err(e, op_name))?;

    let status = response.status;
    let body = response
        .collect()
        .await
        .map_err(|e| map_upstream_err(e, &format!("{op_name} body")))?;

    Ok((status, body))
}

/// Execute an upstream HTTP request with [`TimeoutProfile::OAuth`], read the body,
/// and check that the HTTP status is successful via [`check_oauth_status`].
///
/// Returns the response body bytes.
pub async fn call_oauth_checked(
    upstream_client: &Arc<UpstreamClient>,
    req: openproxy_adapters::upstream::UpstreamRequest,
    provider: &str,
    op_name: &str,
) -> Result<bytes::Bytes> {
    let (status, body) = call_oauth(upstream_client, req, op_name).await?;
    check_oauth_status(status, provider, &body)?;
    Ok(body)
}

/// Execute an upstream HTTP request with [`TimeoutProfile::OAuth`], verify the HTTP status
/// is successful via [`check_oauth_status`], and deserialize the JSON response.
pub async fn call_oauth_json<T: serde::de::DeserializeOwned>(
    upstream_client: &Arc<UpstreamClient>,
    req: openproxy_adapters::upstream::UpstreamRequest,
    provider: &str,
    op_name: &str,
) -> Result<T> {
    let body = call_oauth_checked(upstream_client, req, provider, op_name).await?;
    serde_json::from_slice(&body)
        .map_err(|e| CoreError::Parse(format!("{op_name} parse error: {e}")))
}

/// A borrowed database handle for OAuth paths.
///
/// Supports either the pooled database ([`openproxy_db::DbPool`]) or a shared
/// connection handle ([`Arc<parking_lot::Mutex<rusqlite::Connection>>`]).
///
/// In both variants, writes and reads are offloaded to blocking tasks (`spawn_write`
/// or `spawn_blocking`) where the connection lock is acquired inside the blocking closure,
/// ensuring no SQLite connection or lock is ever held across an `.await` on a Tokio worker thread.
#[derive(Clone, Copy)]
pub enum DbRef<'a> {
    Pool(&'a openproxy_db::DbPool),
    Shared(&'a Arc<parking_lot::Mutex<rusqlite::Connection>>),
}

impl DbRef<'_> {
    /// Writes are offloaded to the serialized writer for Pool, or a blocking task
    /// that acquires the shared connection lock inside. The closure never observes
    /// a Tokio worker thread and no lock guard outlives an `.await`.
    pub async fn with_conn_async<R: Send + 'static>(
        &self,
        f: impl FnOnce(&rusqlite::Connection) -> Result<R> + Send + 'static,
    ) -> Result<R> {
        match self {
            Self::Pool(pool) => pool.spawn_write(move |conn| f(conn)).await,
            Self::Shared(conn) => {
                let conn = Arc::clone(conn);
                tokio::task::spawn_blocking(move || {
                    let guard = conn.lock();
                    f(&guard)
                })
                .await
                .map_err(|e| CoreError::Internal(format!("spawn_blocking join failed: {e}")))?
            }
        }
    }

    /// Read-only pool queries use a reader rather than the serialized writer, or a
    /// blocking task acquiring the shared connection lock inside.
    pub async fn with_read_conn_async<R: Send + 'static>(
        &self,
        f: impl FnOnce(&rusqlite::Connection) -> Result<R> + Send + 'static,
    ) -> Result<R> {
        match self {
            Self::Pool(pool) => pool.spawn_read(f).await,
            Self::Shared(conn) => {
                let conn = Arc::clone(conn);
                tokio::task::spawn_blocking(move || {
                    let guard = conn.lock();
                    f(&guard)
                })
                .await
                .map_err(|e| CoreError::Internal(format!("spawn_blocking join failed: {e}")))?
            }
        }
    }
}

/// The OAuth flow used by a provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OAuthFlow {
    /// RFC 8628 Device Authorization Grant (Kiro, etc.).
    DeviceCode,
    /// Authorization Code with PKCE (Antigravity, Google, etc.).
    AuthorizationCodePkce,
    /// Standard Authorization Code (no PKCE). Requires a client_secret
    /// to exchange the code. Used by providers like Gemini CLI which
    /// embed a secret in their binary (acceptable for server-side use).
    AuthorizationCode,
}

impl OAuthFlow {
    pub fn as_str(&self) -> &'static str {
        match self {
            OAuthFlow::DeviceCode => "device_code",
            OAuthFlow::AuthorizationCodePkce => "authorization_code_pkce",
            OAuthFlow::AuthorizationCode => "authorization_code",
        }
    }
}

pub use openproxy_types::oauth::{DeviceAuthorizationResponse, TokenResponse};

/// Metadata about the OAuth provider that the scheduler needs to refresh
/// tokens. Stored in `accounts.oauth_provider_specific` as JSON.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OAuthProviderMeta {
    /// The flow type used by this provider.
    pub flow: OAuthFlow,
    /// Provider-specific metadata (e.g. client_id, device_code).
    #[serde(default)]
    pub extra: serde_json::Value,
}

/// Provider-specific OAuth logic. Methods are async because they call the
/// provider's OAuth endpoints.
///
/// `OAuthProviderEnum` is generated by [`define_oauth_provider!`], keyed by
/// [`name`](Self::name) and holding `Arc`, so adding a provider needs no new
/// match statements and needs no `Clone`.
pub trait OAuthProvider: Send + Sync {
    /// Human-readable name for logging (e.g. "antigravity").
    fn name(&self) -> &str;

    /// Provider aliases (e.g. `["antigravity-cli"]`).
    fn aliases(&self) -> &'static [&'static str] {
        &[]
    }

    /// The OAuth flow this provider uses.
    fn flow(&self) -> OAuthFlow;

    /// Build the authorization URL. `redirect_uri` is the OAuth callback URL,
    /// which depends on how the user reached the dashboard.
    ///
    /// Returns `(auth_url, code_verifier, code_challenge, state)`. Verifier and
    /// challenge are empty for non-PKCE flows. `state` is random and guards the
    /// callback against CSRF. `Err` for Device Code providers.
    fn build_auth_url(
        &self,
        _redirect_uri: &str,
    ) -> impl std::future::Future<Output = Result<(String, String, String, String)>> + Send {
        std::future::ready(Err(CoreError::Validation(format!(
            "provider '{}' does not support authorization URL",
            self.name()
        ))))
    }

    /// Exchange an authorization code for tokens (PKCE flow). `code_verifier`
    /// comes from [`Self::build_auth_url`] and `redirect_uri` must match the one
    /// used there.
    fn exchange_code(
        &self,
        _code: &str,
        _code_verifier: &str,
        _upstream_client: &Arc<UpstreamClient>,
        _redirect_uri: &str,
    ) -> impl std::future::Future<Output = Result<TokenResponse>> + Send {
        std::future::ready(Err(CoreError::Validation(format!(
            "provider '{}' does not support authorization code exchange",
            self.name()
        ))))
    }

    /// Request a device code and user code (Device Code flow).
    fn request_device_code(
        &self,
        _upstream_client: &Arc<UpstreamClient>,
    ) -> impl std::future::Future<Output = Result<DeviceAuthorizationResponse>> + Send {
        std::future::ready(Err(CoreError::Validation(format!(
            "provider '{}' does not support device code flow",
            self.name()
        ))))
    }

    /// Poll the token endpoint. `Ok(None)` means the authorization is still
    /// pending: retry after `interval` seconds.
    fn poll_device_token(
        &self,
        _device_code: &str,
        _upstream_client: &Arc<UpstreamClient>,
    ) -> impl std::future::Future<Output = Result<Option<TokenResponse>>> + Send {
        std::future::ready(Err(CoreError::Validation(format!(
            "provider '{}' does not support device token polling",
            self.name()
        ))))
    }

    /// Refresh an access token using a refresh token.
    fn refresh_token(
        &self,
        refresh_token: &str,
        upstream_client: &Arc<UpstreamClient>,
        account_id: AccountId,
        db: DbRef<'_>,
    ) -> impl std::future::Future<Output = Result<TokenResponse>> + Send;

    fn refresh_token_with_key(
        &self,
        refresh_token: &str,
        upstream_client: &Arc<UpstreamClient>,
        account_id: AccountId,
        db: DbRef<'_>,
        _master_key: Option<&MasterKey>,
    ) -> impl std::future::Future<Output = Result<TokenResponse>> + Send {
        self.refresh_token(refresh_token, upstream_client, account_id, db)
    }

    /// Non-secret `id_token` claims to persist before `post_exchange` runs,
    /// stored as plaintext JSON in `accounts.oauth_provider_specific`.
    fn provider_specific_from_token(&self, _token: &TokenResponse) -> Option<String> {
        None
    }

    /// Optional email extracted directly from a token response.
    fn email_from_token(&self, _token: &TokenResponse) -> Option<String> {
        None
    }

    /// Write provider state that only a refresh knows about.
    ///
    /// Runs after [`Self::refresh_token`] succeeded and the generic tokens are
    /// stored, with the master key available so encrypted blobs can be rewritten
    /// in place. Providers whose credential lives somewhere the generic path
    /// does not touch override this; the default writes nothing.
    ///
    /// A failure here is reported but must not discard the renewed tokens: they
    /// are already stored and the next cycle retries.
    fn persist_refreshed_state(
        &self,
        _account_id: AccountId,
        _db: DbRef<'_>,
        _master_key: &MasterKey,
        _token: &TokenResponse,
    ) -> impl std::future::Future<Output = Result<()>> + Send {
        async move { Ok(()) }
    }

    /// Where a signed-in account answers its data-sharing state, when the
    /// provider's hosted offer gates inference on it (River Pilot). The
    /// default is `None`: the provider has no such setting to offer.
    fn sharing_url(&self) -> Option<String> {
        None
    }

    /// Whether this provider supports token refresh via a refresh token.
    ///
    /// Providers that do not support token refresh (e.g. Z.ai / ZCode where
    /// tokens are session-only and require manual re-authentication) return `false`.
    /// The refresh scheduler and background checkers will skip refresh attempts
    /// for such providers instead of continuously failing and degrading health.
    fn supports_refresh(&self) -> bool {
        true
    }

    ///
    /// Providers issuing permanent session credentials (no refresh grant
    /// exists and the issuer does not enforce the token's own `exp` claim)
    /// return `false` so no `expires_at` is recorded: a fabricated deadline
    /// would send the account through refresh paths that can never succeed.
    fn access_tokens_expire(&self) -> bool {
        true
    }

    /// Post-exchange hook, called after tokens are stored for extra setup such as
    /// fetching user info.
    ///
    /// Takes `&Arc<DbPool>` rather than `&Connection` because SQLite connections
    /// are not `Sync`. Contract: reads and writes are offloaded to the blocking
    /// pool, and every database guard is released before awaiting provider HTTP.
    fn post_exchange(
        &self,
        _account_id: AccountId,
        _db_pool: &std::sync::Arc<openproxy_db::DbPool>,
        _master_key: &MasterKey,
        _upstream: &Arc<UpstreamClient>,
    ) -> impl std::future::Future<Output = Result<()>> + Send {
        async move { Ok(()) }
    }
}

#[macro_export]
macro_rules! define_oauth_provider {
    (
        $(#[$meta:meta])*
        pub enum OAuthProviderEnum {
            builtins {
                $(
                    $(#[$b_varmeta:meta])*
                    $b_variant:ident($b_inner:ty)
                ),+ $(,)?
            }
            custom {
                $(
                    $(#[$c_varmeta:meta])*
                    $c_variant:ident($c_inner:ty)
                ),+ $(,)?
            }
        }
    ) => {
        $(#[$meta])*
        #[derive(Clone)]
        pub enum OAuthProviderEnum {
            $(
                $(#[$b_varmeta])*
                $b_variant($b_inner),
            )+
            $(
                $(#[$c_varmeta])*
                $c_variant($c_inner)
            ),+
        }

        impl OAuthProviderEnum {
            pub fn builtin_providers() -> Vec<OAuthProviderEnum> {
                vec![
                    $( $(#[$b_varmeta])* OAuthProviderEnum::$b_variant(<$b_inner>::new()) ),+
                ]
            }
        }

        impl OAuthProvider for OAuthProviderEnum {
            fn name(&self) -> &str {
                match self {
                    $( Self::$b_variant(inner) => inner.name(), )+
                    $( Self::$c_variant(inner) => inner.name(), )+
                }
            }
            fn aliases(&self) -> &'static [&'static str] {
                match self {
                    $( Self::$b_variant(inner) => inner.aliases(), )+
                    $( Self::$c_variant(inner) => inner.aliases(), )+
                }
            }
            fn flow(&self) -> OAuthFlow {
                match self {
                    $( Self::$b_variant(inner) => inner.flow(), )+
                    $( Self::$c_variant(inner) => inner.flow(), )+
                }
            }
            async fn build_auth_url(&self, redirect_uri: &str) -> Result<(String, String, String, String)> {
                match self {
                    $( Self::$b_variant(inner) => inner.build_auth_url(redirect_uri).await, )+
                    $( Self::$c_variant(inner) => inner.build_auth_url(redirect_uri).await, )+
                }
            }
            async fn exchange_code(
                &self,
                code: &str,
                code_verifier: &str,
                upstream_client: &std::sync::Arc<openproxy_adapters::upstream::UpstreamClient>,
                redirect_uri: &str,
            ) -> Result<TokenResponse> {
                match self {
                    $( Self::$b_variant(inner) => inner.exchange_code(code, code_verifier, upstream_client, redirect_uri).await, )+
                    $( Self::$c_variant(inner) => inner.exchange_code(code, code_verifier, upstream_client, redirect_uri).await, )+
                }
            }
            async fn request_device_code(
                &self,
                upstream_client: &std::sync::Arc<openproxy_adapters::upstream::UpstreamClient>,
            ) -> Result<DeviceAuthorizationResponse> {
                match self {
                    $( Self::$b_variant(inner) => inner.request_device_code(upstream_client).await, )+
                    $( Self::$c_variant(inner) => inner.request_device_code(upstream_client).await, )+
                }
            }
            async fn poll_device_token(
                &self,
                device_code: &str,
                upstream_client: &std::sync::Arc<openproxy_adapters::upstream::UpstreamClient>,
            ) -> Result<Option<TokenResponse>> {
                match self {
                    $( Self::$b_variant(inner) => inner.poll_device_token(device_code, upstream_client).await, )+
                    $( Self::$c_variant(inner) => inner.poll_device_token(device_code, upstream_client).await, )+
                }
            }
            async fn refresh_token(
                &self,
                refresh_token: &str,
                upstream_client: &std::sync::Arc<openproxy_adapters::upstream::UpstreamClient>,
                account_id: AccountId,
                db: DbRef<'_>,
            ) -> Result<TokenResponse> {
                match self {
                    $( Self::$b_variant(inner) => inner.refresh_token(refresh_token, upstream_client, account_id, db).await, )+
                    $( Self::$c_variant(inner) => inner.refresh_token(refresh_token, upstream_client, account_id, db).await, )+
                }
            }
            async fn refresh_token_with_key(
                &self,
                refresh_token: &str,
                upstream_client: &std::sync::Arc<openproxy_adapters::upstream::UpstreamClient>,
                account_id: AccountId,
                db: DbRef<'_>,
                master_key: Option<&MasterKey>,
            ) -> Result<TokenResponse> {
                match self {
                    $( Self::$b_variant(inner) => inner.refresh_token_with_key(refresh_token, upstream_client, account_id, db, master_key).await, )+
                    $( Self::$c_variant(inner) => inner.refresh_token_with_key(refresh_token, upstream_client, account_id, db, master_key).await, )+
                }
            }
            fn provider_specific_from_token(&self, token: &TokenResponse) -> Option<String> {
                match self {
                    $( Self::$b_variant(inner) => inner.provider_specific_from_token(token), )+
                    $( Self::$c_variant(inner) => inner.provider_specific_from_token(token), )+
                }
            }
            async fn persist_refreshed_state(
                &self,
                account_id: AccountId,
                db: DbRef<'_>,
                master_key: &MasterKey,
                token: &TokenResponse,
            ) -> Result<()> {
                match self {
                    $( Self::$b_variant(inner) => inner.persist_refreshed_state(account_id, db, master_key, token).await, )+
                    $( Self::$c_variant(inner) => inner.persist_refreshed_state(account_id, db, master_key, token).await, )+
                }
            }
            fn email_from_token(&self, token: &TokenResponse) -> Option<String> {
                match self {
                    $( Self::$b_variant(inner) => inner.email_from_token(token), )+
                    $( Self::$c_variant(inner) => inner.email_from_token(token), )+
                }
            }
            fn sharing_url(&self) -> Option<String> {
                match self {
                    $( Self::$b_variant(inner) => inner.sharing_url(), )+
                    $( Self::$c_variant(inner) => inner.sharing_url(), )+
                }
            }
            fn supports_refresh(&self) -> bool {
                match self {
                    $( Self::$b_variant(inner) => inner.supports_refresh(), )+
                    $( Self::$c_variant(inner) => inner.supports_refresh(), )+
                }
            }
            fn access_tokens_expire(&self) -> bool {
                match self {
                    $( Self::$b_variant(inner) => inner.access_tokens_expire(), )+
                    $( Self::$c_variant(inner) => inner.access_tokens_expire(), )+
                }
            }
            async fn post_exchange(
                &self,
                account_id: AccountId,
                db_pool: &std::sync::Arc<openproxy_db::DbPool>,
                master_key: &MasterKey,
                upstream: &std::sync::Arc<openproxy_adapters::upstream::UpstreamClient>,
            ) -> Result<()> {
                match self {
                    $( Self::$b_variant(inner) => inner.post_exchange(account_id, db_pool, master_key, upstream).await, )+
                    $( Self::$c_variant(inner) => inner.post_exchange(account_id, db_pool, master_key, upstream).await, )+
                }
            }
        }
    }
}

define_oauth_provider! {
    pub enum OAuthProviderEnum {
        builtins {
            Antigravity(self::antigravity::AntigravityOAuthProvider),
            ClaudeCode(self::claude_code::ClaudeCodeOAuthProvider),
            CodeBuddy(self::codebuddy::CodeBuddyOAuthProvider),
            Codex(self::codex::CodexOAuthProvider),
            Cline(self::cline::ClineOAuthProvider),
            Devin(self::devin::DevinOAuthProvider),
            Eac(self::eac::EacOAuthProvider),
            Kiro(self::kiro::KiroOAuthProvider),
            MiniMax(self::minimax::MiniMaxOAuthProvider),
            Nous(self::nous::NousOAuthProvider),
            River(self::river::RiverOAuthProvider),
            Zai(self::zai::ZaiOAuthProvider),
        }
        custom {
            Generic(std::sync::Arc<self::generic::GenericOAuthProvider>),
        }
    }
}

pub mod refresh;
pub mod registry;

#[cfg(test)]
#[path = "../../tests/unit/oauth__tests.rs"]
mod tests;

pub use refresh::*;
#[cfg(test)]
pub(crate) use refresh::{BASE_BACKOFF_SECS, MAX_BACKOFF_SECS, backoff_seconds};
pub use registry::*;
pub use tokio_util::sync::CancellationToken;
