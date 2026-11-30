//! Kiro AI (AWS SSO OIDC) OAuth provider.

pub mod profiles;
pub mod registration;

#[cfg(test)]
mod tests;

pub use profiles::*;
pub use registration::*;

use rusqlite::{OptionalExtension, params};
use std::sync::Arc;

use crate::error::{CoreError, Result};
use crate::ids::AccountId;
use crate::oauth::{DeviceAuthorizationResponse, OAuthFlow, OAuthProvider, TokenResponse};
use openproxy_adapters::upstream::{
    CancellationToken, TimeoutProfile, UpstreamClient, UpstreamRequest,
};
use openproxy_db::secrets::MasterKey;

#[derive(Clone)]
pub struct KiroOAuthProvider;

impl KiroOAuthProvider {
    pub fn new() -> Self {
        Self
    }
}

impl Default for KiroOAuthProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl OAuthProvider for KiroOAuthProvider {
    fn name(&self) -> &'static str {
        "kiro"
    }

    fn flow(&self) -> OAuthFlow {
        OAuthFlow::DeviceCode
    }

    fn build_auth_url(
        &self,
        _redirect_uri: &str,
    ) -> impl std::future::Future<Output = Result<(String, String, String, String)>> + Send {
        std::future::ready(Err(CoreError::Validation(
            "kiro uses device code flow, not PKCE".into(),
        )))
    }

    fn exchange_code(
        &self,
        _code: &str,
        _code_verifier: &str,
        _upstream_client: &Arc<UpstreamClient>,
        _redirect_uri: &str,
    ) -> impl std::future::Future<Output = Result<TokenResponse>> + Send {
        std::future::ready(Err(CoreError::Validation(
            "kiro uses device code flow, not authorization code".into(),
        )))
    }

    async fn request_device_code(
        &self,
        upstream_client: &Arc<UpstreamClient>,
    ) -> Result<DeviceAuthorizationResponse> {
        let register_body = serde_json::to_vec(&RegisterClientRequest {
            client_name: "openproxy-kiro".into(),
            client_type: "public".into(),
            scopes: SCOPES
                .iter()
                .map(std::string::ToString::to_string)
                .collect(),
            grant_types: vec![
                "urn:ietf:params:oauth:grant-type:device_code".into(),
                "refresh_token".into(),
            ],
        })
        .map_err(|e| CoreError::Parse(format!("kiro register serialize: {e}")))?;
        let register_url = kiro_register_url(None);
        let register_req =
            UpstreamRequest::post_json(&register_url, bytes::Bytes::from(register_body));

        let client: RegisterClientResponse = crate::oauth::call_oauth_json(
            upstream_client,
            register_req,
            "kiro",
            "kiro client register",
        )
        .await?;

        let auth_body = serde_json::json!({
            "clientId": client.client_id,
            "clientSecret": client.client_secret,
            "startUrl": "https://view.awsapps.com/start",
        });
        let auth_body_bytes = serde_json::to_vec(&auth_body)
            .map_err(|e| CoreError::Parse(format!("kiro device auth serialize: {e}")))?;
        let auth_url = kiro_device_auth_url(None);
        let device_auth_req =
            UpstreamRequest::post_json(&auth_url, bytes::Bytes::from(auth_body_bytes));

        let dar: DeviceAuthorizationResponse = crate::oauth::call_oauth_json(
            upstream_client,
            device_auth_req,
            "kiro",
            "kiro device authorization",
        )
        .await?;

        store_client_for_device(&dar.device_code, client.client_id, client.client_secret);

        Ok(dar)
    }

    async fn poll_device_token(
        &self,
        device_code: &str,
        upstream_client: &Arc<UpstreamClient>,
    ) -> Result<Option<TokenResponse>> {
        let (cid, csec) = peek_client_for_device(device_code).unwrap_or_default();
        let body = serde_json::json!({
            "clientId": cid,
            "clientSecret": csec,
            "deviceCode": device_code,
            "grantType": "urn:ietf:params:oauth:grant-type:device_code",
        });
        let body_bytes = serde_json::to_vec(&body)
            .map_err(|e| CoreError::Parse(format!("kiro device poll serialize: {e}")))?;
        let tok_url = kiro_token_url(None);
        let req = UpstreamRequest::post_json(&tok_url, bytes::Bytes::from(body_bytes));

        let (status, body) =
            crate::oauth::call_oauth(upstream_client, req, "kiro device poll").await?;

        if status.as_u16() == 400 || status.as_u16() == 428 {
            return Ok(None);
        }

        super::check_oauth_status(status, "kiro", &body)?;

        serde_json::from_slice::<TokenResponse>(&body)
            .map(Some)
            .map_err(|e| CoreError::Parse(format!("kiro token parse: {e}")))
    }

    async fn refresh_token(
        &self,
        refresh_token: &str,
        upstream_client: &Arc<UpstreamClient>,
        account_id: AccountId,
        db: crate::oauth::DbRef<'_>,
    ) -> Result<TokenResponse> {
        self.refresh_token_with_key(refresh_token, upstream_client, account_id, db, None)
            .await
    }

    async fn refresh_token_with_key(
        &self,
        refresh_token: &str,
        upstream_client: &Arc<UpstreamClient>,
        account_id: AccountId,
        db: crate::oauth::DbRef<'_>,
        master_key: Option<&MasterKey>,
    ) -> Result<TokenResponse> {
        let read_mk = master_key.cloned();
        let meta = db
            .with_read_conn_async(move |conn| {
                read_profile_meta_with_key(conn, account_id, read_mk.as_ref())
            })
            .await?
            .unwrap_or_else(KiroProviderMeta::default);

        let region = if meta.region.is_empty() {
            DEFAULT_REGION
        } else {
            meta.region.as_str()
        };
        let token_url = kiro_token_url(Some(region));

        if meta.auth_method.as_deref() == Some("imported")
            || (meta.client_id.is_empty() && meta.client_secret.is_empty())
        {
            let social_token_url = kiro_social_token_url();
            let body = serde_json::json!({
                "refreshToken": refresh_token,
            });
            let body_bytes = serde_json::to_vec(&body).map_err(|e| {
                CoreError::Parse(format!("kiro social token refresh serialize: {e}"))
            })?;
            let req = UpstreamRequest::post_json(&social_token_url, bytes::Bytes::from(body_bytes));

            let body_bytes = crate::oauth::call_oauth_checked(
                upstream_client,
                req,
                "kiro",
                "kiro social token refresh",
            )
            .await?;

            let mut data: serde_json::Value = serde_json::from_slice(&body_bytes)
                .map_err(|e| CoreError::Parse(format!("kiro social token refresh parse: {e}")))?;

            if data.get("refreshToken").is_none()
                && data.get("refresh_token").is_none()
                && let Some(obj) = data.as_object_mut()
            {
                obj.insert(
                    "refresh_token".to_string(),
                    serde_json::json!(refresh_token),
                );
            }
            if data.get("token_type").is_none()
                && data.get("tokenType").is_none()
                && let Some(obj) = data.as_object_mut()
            {
                obj.insert("token_type".to_string(), serde_json::json!("Bearer"));
            }
            if data.get("expiresIn").is_none()
                && data.get("expires_in").is_none()
                && let Some(obj) = data.as_object_mut()
            {
                obj.insert("expires_in".to_string(), serde_json::json!(3600));
            }

            return <TokenResponse as serde::Deserialize>::deserialize(&data)
                .map_err(|e| CoreError::Parse(format!("kiro social token refresh map: {e}")));
        }

        let body = serde_json::json!({
            "clientId": meta.client_id,
            "clientSecret": meta.client_secret,
            "refreshToken": refresh_token,
            "grantType": "refresh_token",
        });
        let body_bytes = serde_json::to_vec(&body)
            .map_err(|e| CoreError::Parse(format!("kiro token refresh serialize: {e}")))?;
        let req = UpstreamRequest::post_json(&token_url, bytes::Bytes::from(body_bytes));

        let (status, body_bytes) =
            crate::oauth::call_oauth(upstream_client, req, "kiro token refresh").await?;

        let mut success_body = None;
        if status.is_success() {
            success_body = Some(bytes::Bytes::clone(&body_bytes));
        } else {
            tracing::warn!(
                account = account_id.0,
                status = status.as_u16(),
                "kiro token refresh failed; attempting dynamic client re-registration..."
            );
            if let Ok((new_cid, new_csec)) = register_oidc_client(upstream_client, region).await {
                let retry_body = serde_json::json!({
                    "clientId": new_cid,
                    "clientSecret": new_csec,
                    "refreshToken": refresh_token,
                    "grantType": "refresh_token",
                });
                let retry_body_bytes = serde_json::to_vec(&retry_body).map_err(|e| {
                    CoreError::Parse(format!("kiro token refresh retry serialize: {e}"))
                })?;
                let retry_req =
                    UpstreamRequest::post_json(&token_url, bytes::Bytes::from(retry_body_bytes));
                let retry_cancel = CancellationToken::new();
                if let Ok(retry_resp) = upstream_client
                    .call(retry_req, TimeoutProfile::OAuth, retry_cancel)
                    .await
                {
                    let retry_status = retry_resp.status;
                    if let Ok(retry_bytes) = retry_resp.collect().await
                        && retry_status.is_success()
                    {
                        let mut updated_meta = meta.clone();
                        updated_meta.client_id = new_cid;
                        updated_meta.client_secret = new_csec;
                        match master_key.cloned().or_else(profiles::master_key) {
                            Some(mk) => {
                                let write_account = account_id;
                                let write_meta = updated_meta.clone();
                                db.with_conn_async(move |conn| {
                                    profiles::store_kiro_provider_specific(
                                        conn,
                                        write_account,
                                        &write_meta,
                                        Some(&mk),
                                    )
                                    .map_err(openproxy_db::error::map_db_error)
                                })
                                .await?;
                            }
                            None => {
                                // Refuse to downgrade the sealed blob to
                                // plaintext; the next refresh re-registers.
                                tracing::warn!(
                                    account = account_id.0,
                                    "kiro client re-registration: meta write skipped, no master key"
                                );
                            }
                        }
                        success_body = Some(retry_bytes);
                    }
                }
            }
        }

        let Some(final_body) = success_body else {
            let body_str = String::from_utf8_lossy(&body_bytes).to_string();
            return Err(CoreError::upstream_error(
                status.as_u16(),
                "kiro",
                "<oauth>",
                body_str,
                false,
            ));
        };

        let mut data: serde_json::Value = serde_json::from_slice(&final_body)
            .map_err(|e| CoreError::Parse(format!("kiro token refresh parse: {e}")))?;
        if data.get("refresh_token").is_none()
            && data.get("refreshToken").is_none()
            && let Some(obj) = data.as_object_mut()
        {
            obj.insert(
                "refresh_token".to_string(),
                serde_json::json!(refresh_token),
            );
        }
        if data.get("expires_in").is_none()
            && data.get("expiresIn").is_none()
            && let Some(obj) = data.as_object_mut()
        {
            obj.insert("expires_in".to_string(), serde_json::json!(3600));
        }
        if data.get("token_type").is_none()
            && data.get("tokenType").is_none()
            && let Some(obj) = data.as_object_mut()
        {
            obj.insert("token_type".to_string(), serde_json::json!("Bearer"));
        }

        <TokenResponse as serde::Deserialize>::deserialize(&data)
            .map_err(|e| CoreError::Parse(format!("kiro token refresh map: {e}")))
    }

    async fn post_exchange(
        &self,
        account_id: AccountId,
        db_pool: &std::sync::Arc<openproxy_db::DbPool>,
        master_key: &MasterKey,
        upstream: &Arc<UpstreamClient>,
    ) -> Result<()> {
        let (access_token, mut meta) = {
            let db_pool = Arc::clone(db_pool);
            let master_key = master_key.clone();

            tokio::task::spawn_blocking(move || {
                let conn = db_pool.writer();
                let access_token =
                    crate::accounts::decrypt_access_token(&conn, account_id, &master_key)?;

                let raw: Option<Option<String>> = conn
                    .query_row(
                        "SELECT oauth_provider_specific FROM accounts WHERE id = ?1",
                        params![account_id.0],
                        |r| r.get::<_, Option<String>>(0),
                    )
                    .optional()
                    .map_err(|e| CoreError::Database {
                        message: format!(
                            "kiro post_exchange read meta for account {}: {}",
                            account_id.0, e
                        ),
                        source: Some(std::sync::Arc::new(e)),
                    })?;
                let raw = raw.flatten();

                let meta: KiroProviderMeta = match profiles::parse_kiro_provider_specific(
                    raw.as_deref(),
                    Some(&master_key),
                ) {
                    Ok(meta) => meta,
                    Err(e) => {
                        tracing::warn!(
                            account = account_id.0,
                            error = %e,
                            "kiro post_exchange: unreadable provider_specific; using default meta"
                        );
                        KiroProviderMeta::default()
                    }
                };

                Ok::<_, CoreError>((access_token, meta))
            })
            .await??
        };

        match list_available_profiles(upstream, &access_token, &meta.region).await {
            Ok(Some(arn)) => {
                meta.profile_arn = Some(arn);
            }
            Ok(None) => {
                tracing::info!(
                    account = account_id.0,
                    "kiro post_exchange: no profiles available; profileArn left empty"
                );
            }
            Err(e) => {
                tracing::warn!(
                    account = account_id.0,
                    error = %e,
                    "kiro post_exchange: list_available_profiles failed (likely restricted account access); proceeding without profileArn"
                );
            }
        }

        let master_key = master_key.clone();
        let db_pool = Arc::clone(db_pool);
        tokio::task::spawn_blocking(move || -> std::result::Result<(), CoreError> {
            let conn = db_pool.writer();
            profiles::store_kiro_provider_specific(&conn, account_id, &meta, Some(&master_key))?;
            Ok(())
        })
        .await??;

        Ok(())
    }
}
