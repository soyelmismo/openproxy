//! Manual Codex rate limit reset credit operations.

use openproxy_adapters::CancellationToken;
use openproxy_adapters::adapters::codex::quota::{
    CodexResetCredit, CodexResetOutcome, build_codex_consume_reset_request,
    build_codex_reset_credits_request, parse_codex_consume_response, parse_codex_reset_credits,
};
use openproxy_adapters::upstream::{
    TimeoutProfile, UpstreamClient, UpstreamRequest, UpstreamResponse,
};
use openproxy_db::DbPool;
use openproxy_db::secrets::MasterKey;
use openproxy_types::ids::AccountId;
use openproxy_types::{CoreError, Result, ResultExt};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

use crate::accounts;
use crate::admin;
use crate::oauth::{DbRef, OAuthProviderRegistry, OAuthRefreshParams, TokenRefreshCoordinator};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodexResetResult {
    pub success: bool,
    pub outcome: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodexResetListResponse {
    pub available_count: u32,
    pub credits: Vec<CodexResetCredit>,
}

struct AccountCodexContext {
    access_token: String,
    refresh_token: Option<String>,
    provider_specific: Option<Box<str>>,
}

struct CodexCallDeps<'a> {
    account_id: AccountId,
    db_pool: &'a Arc<DbPool>,
    master_key: &'a Arc<MasterKey>,
    upstream_client: &'a Arc<UpstreamClient>,
    oauth_registry: &'a Arc<OAuthProviderRegistry>,
}

async fn load_codex_context(
    account_id: AccountId,
    db_pool: &Arc<DbPool>,
    master_key: &Arc<MasterKey>,
) -> Result<AccountCodexContext> {
    let pool = Arc::clone(db_pool);
    let key = Arc::clone(master_key);

    tokio::task::spawn_blocking(move || {
        let r = pool.reader();
        let acc = admin::account_for_quota_refresh(&r, account_id, key.as_ref())?;

        if acc.provider_id.as_str() != "codex" {
            return Err(CoreError::Validation(
                "Codex reset credits can only be redeemed for Codex accounts".into(),
            ));
        }

        if acc.auth_type.as_ref() != "oauth" {
            return Err(CoreError::Validation(
                "Codex reset credits require an OAuth account".into(),
            ));
        }

        let access_token = accounts::decrypt_access_token(&r, account_id, &key)?;
        let refresh_token = accounts::decrypt_refresh_token(&r, account_id, &key)
            .ok()
            .flatten();

        Ok(AccountCodexContext {
            access_token,
            refresh_token,
            provider_specific: acc.oauth_provider_specific,
        })
    })
    .await
    .map_err(|e| CoreError::Internal(e.to_string()))?
}

async fn try_refresh_codex_token(deps: &CodexCallDeps<'_>, refresh_token: &str) -> Result<String> {
    let Some(provider) = deps.oauth_registry.get("codex") else {
        return Err(CoreError::Internal(
            "codex oauth provider not registered".into(),
        ));
    };

    TokenRefreshCoordinator::global()
        .refresh_and_store(OAuthRefreshParams {
            provider_id: "codex",
            provider,
            refresh_token,
            upstream_client: deps.upstream_client,
            account_id: deps.account_id,
            db: DbRef::Pool(deps.db_pool.as_ref()),
            master_key: deps.master_key.as_ref(),
            force: true,
        })
        .await?;

    let pool = Arc::clone(deps.db_pool);
    let key = Arc::clone(deps.master_key);
    let account_id = deps.account_id;
    tokio::task::spawn_blocking(move || {
        let r = pool.reader();
        accounts::decrypt_access_token(&r, account_id, &key)
    })
    .await
    .map_err(|e| CoreError::Internal(e.to_string()))?
}

/// Send a Codex upstream request, refreshing the OAuth access token once on 401/403.
async fn call_codex_with_refresh<F>(
    deps: &CodexCallDeps<'_>,
    ctx: &mut AccountCodexContext,
    cancel: &CancellationToken,
    build_req: F,
) -> Result<UpstreamResponse>
where
    F: Fn(&str, Option<&str>) -> UpstreamRequest,
{
    call_codex_with_refresh_using(
        deps.upstream_client,
        ctx,
        cancel,
        build_req,
        |rt| async move { try_refresh_codex_token(deps, &rt).await },
    )
    .await
}

async fn call_codex_with_refresh_using<F, R, Fut>(
    upstream_client: &Arc<UpstreamClient>,
    ctx: &mut AccountCodexContext,
    cancel: &CancellationToken,
    build_req: F,
    refresh: R,
) -> Result<UpstreamResponse>
where
    F: Fn(&str, Option<&str>) -> UpstreamRequest,
    R: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = Result<String>>,
{
    let req = build_req(&ctx.access_token, ctx.provider_specific.as_deref());
    let mut resp = upstream_client
        .call(req, TimeoutProfile::Chat, cancel.clone())
        .await
        .map_err(|e| CoreError::UpstreamConnection(e.to_string()))?;

    if (resp.status.as_u16() == 401 || resp.status.as_u16() == 403)
        && let Some(ref rt) = ctx.refresh_token
        && let Ok(new_token) = refresh(rt.clone()).await
    {
        ctx.access_token = new_token;
        let retry_req = build_req(&ctx.access_token, ctx.provider_specific.as_deref());
        if let Ok(retry_resp) = upstream_client
            .call(retry_req, TimeoutProfile::Chat, cancel.clone())
            .await
        {
            resp = retry_resp;
        }
    }

    Ok(resp)
}

async fn parse_reset_credits_response(
    resp: UpstreamResponse,
) -> Result<(Vec<CodexResetCredit>, u32)> {
    let status = resp.status.as_u16();
    let body = resp
        .collect()
        .await
        .map_err(|e| CoreError::UpstreamConnection(e.to_string()))?;
    let json: serde_json::Value =
        serde_json::from_slice(&body).ctx_parse("codex reset credits parse")?;

    if !(200..300).contains(&status) {
        return Err(CoreError::upstream_error(
            status,
            "codex",
            "codex-reset-list",
            json.to_string(),
            false,
        ));
    }

    parse_codex_reset_credits(&json)
}

async fn fetch_codex_reset_credits(
    deps: &CodexCallDeps<'_>,
    ctx: &mut AccountCodexContext,
    cancel: &CancellationToken,
) -> Result<(Vec<CodexResetCredit>, u32)> {
    let resp =
        call_codex_with_refresh(deps, ctx, cancel, build_codex_reset_credits_request).await?;
    parse_reset_credits_response(resp).await
}

pub async fn list_codex_account_resets(
    account_id: AccountId,
    db_pool: &Arc<DbPool>,
    master_key: &Arc<MasterKey>,
    upstream_client: &Arc<UpstreamClient>,
    oauth_registry: &Arc<OAuthProviderRegistry>,
) -> Result<CodexResetListResponse> {
    let deps = CodexCallDeps {
        account_id,
        db_pool,
        master_key,
        upstream_client,
        oauth_registry,
    };
    let mut ctx = load_codex_context(account_id, db_pool, master_key).await?;
    let cancel = CancellationToken::new();
    let (credits, available_count) = fetch_codex_reset_credits(&deps, &mut ctx, &cancel).await?;

    Ok(CodexResetListResponse {
        available_count,
        credits,
    })
}

pub async fn redeem_codex_account_reset(
    account_id: AccountId,
    target_credit_id: Option<&str>,
    db_pool: &Arc<DbPool>,
    master_key: &Arc<MasterKey>,
    upstream_client: &Arc<UpstreamClient>,
    oauth_registry: &Arc<OAuthProviderRegistry>,
) -> Result<CodexResetResult> {
    let deps = CodexCallDeps {
        account_id,
        db_pool,
        master_key,
        upstream_client,
        oauth_registry,
    };
    let mut ctx = load_codex_context(account_id, db_pool, master_key).await?;
    let cancel = CancellationToken::new();
    let (credits, _) = fetch_codex_reset_credits(&deps, &mut ctx, &cancel).await?;

    let target_credit = if let Some(target_id) = target_credit_id.filter(|s| !s.trim().is_empty()) {
        credits
            .into_iter()
            .find(|c| c.id == target_id)
            .unwrap_or_else(|| CodexResetCredit {
                id: target_id.to_string(),
                reset_type: None,
                status: None,
                expires_at: None,
                title: None,
                description: None,
            })
    } else {
        let Some(first) = credits.into_iter().next() else {
            return Ok(CodexResetResult {
                success: false,
                outcome: CodexResetOutcome::NoCredit.as_str().into(),
                message: "No Codex reset credits are available for this account.".into(),
            });
        };
        first
    };

    let idempotency_key = uuid::Uuid::new_v4().to_string();
    let consume_resp = call_codex_with_refresh(&deps, &mut ctx, &cancel, |token, spec| {
        build_codex_consume_reset_request(token, spec, &idempotency_key, &target_credit.id)
    })
    .await?;

    let consume_status = consume_resp.status.as_u16();
    let consume_body = consume_resp
        .collect()
        .await
        .map_err(|e| CoreError::UpstreamConnection(e.to_string()))?;
    let consume_json: serde_json::Value =
        serde_json::from_slice(&consume_body).unwrap_or_else(|_| {
            serde_json::Value::String(String::from_utf8_lossy(&consume_body).into_owned())
        });

    let outcome = parse_codex_consume_response(consume_status, &consume_json)?;

    let (success, message) = match outcome {
        CodexResetOutcome::Reset => {
            // Trigger automatic quota refresh so UI and DB get the fresh limit immediately!
            let _ = Box::pin(crate::quota_sync::refresh_single_account_quota(
                account_id,
                db_pool,
                master_key,
                &["codex"],
                upstream_client,
                oauth_registry,
            ))
            .await;
            (
                true,
                "Codex rate limit reset credit applied successfully.".to_string(),
            )
        }
        CodexResetOutcome::AlreadyRedeemed => {
            let _ = Box::pin(crate::quota_sync::refresh_single_account_quota(
                account_id,
                db_pool,
                master_key,
                &["codex"],
                upstream_client,
                oauth_registry,
            ))
            .await;
            (
                true,
                "Codex rate limit reset credit was already redeemed.".to_string(),
            )
        }
        CodexResetOutcome::NothingToReset => (
            false,
            "No exhausted Codex usage limit can be reset right now.".to_string(),
        ),
        CodexResetOutcome::NoCredit => (false, "No Codex reset credits are available.".to_string()),
    };

    Ok(CodexResetResult {
        success,
        outcome: outcome.as_str().to_string(),
        message,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::get;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn call_codex_with_refresh_retries_once_on_401_and_403_and_parses_200() {
        for reject_status in [StatusCode::UNAUTHORIZED, StatusCode::FORBIDDEN] {
            let calls = Arc::new(AtomicUsize::new(0));
            let calls_handler = Arc::clone(&calls);
            let app = Router::new().route(
                "/resets",
                get(move |headers: HeaderMap| {
                    let calls = Arc::clone(&calls_handler);
                    async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        let auth = headers
                            .get(http::header::AUTHORIZATION)
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("");
                        if auth == "Bearer fresh-token" {
                            (
                                StatusCode::OK,
                                r#"{"credits":[{"id":"c-1","status":"available"}],"available_count":1}"#,
                            )
                        } else {
                            (reject_status, r#"{"error":"expired"}"#)
                        }
                    }
                }),
            );

            let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
            let addr = listener.local_addr().expect("addr");
            tokio::spawn(async move {
                let _ = axum::serve(listener, app).await;
            });

            let client = UpstreamClient::new();
            let cancel = CancellationToken::new();
            let mut ctx = AccountCodexContext {
                access_token: "stale-token".into(),
                refresh_token: Some("rt-123".into()),
                provider_specific: None,
            };
            let refresh_calls = Arc::new(AtomicUsize::new(0));
            let rc = Arc::clone(&refresh_calls);

            let resp = call_codex_with_refresh_using(
                &client,
                &mut ctx,
                &cancel,
                |token, _| {
                    let mut req =
                        UpstreamRequest::get(format!("http://{addr}/resets")).with_bearer(token);
                    req.allow_loopback = true;
                    req
                },
                |rt| {
                    assert_eq!(rt, "rt-123");
                    rc.fetch_add(1, Ordering::SeqCst);
                    async { Ok("fresh-token".to_string()) }
                },
            )
            .await
            .expect("call_codex_with_refresh_using");

            let (credits, available) = parse_reset_credits_response(resp)
                .await
                .expect("parsed 200 after retry");
            assert_eq!(available, 1);
            assert_eq!(credits[0].id, "c-1");
            assert_eq!(ctx.access_token, "fresh-token");
            assert_eq!(refresh_calls.load(Ordering::SeqCst), 1);
            assert_eq!(calls.load(Ordering::SeqCst), 2);
        }
    }

    #[tokio::test]
    async fn parse_reset_credits_response_propagates_non_2xx_upstream_error() {
        let app = Router::new().route(
            "/err",
            get(|| async { (StatusCode::INTERNAL_SERVER_ERROR, r#"{"error":"boom"}"#) }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = UpstreamClient::new();
        let cancel = CancellationToken::new();
        let mut ctx = AccountCodexContext {
            access_token: "tok".into(),
            refresh_token: None,
            provider_specific: None,
        };
        let resp = call_codex_with_refresh_using(
            &client,
            &mut ctx,
            &cancel,
            |token, _| {
                let mut req = UpstreamRequest::get(format!("http://{addr}/err")).with_bearer(token);
                req.allow_loopback = true;
                req
            },
            |_| async { panic!("must not refresh on 500") },
        )
        .await
        .expect("http response");

        let err = parse_reset_credits_response(resp)
            .await
            .expect_err("500 must map to error");
        assert_eq!(err.http_status(), 500);
    }
}
