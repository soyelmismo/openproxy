//! `POST /v1/tokenize` — proxy the `v1internal:countTokens` upstream call.
//!
//! Only the `antigravity` provider is wired; every other provider returns
//! `501 Not Implemented` with a structured error envelope so the client can tell
//! "not supported" from a real server failure.
//!
//! Mounted under `/v1` and applies `auth_middleware` locally so unauthenticated
//! clients cannot consume upstream antigravity quota via `v1internal:countTokens`.
//! Routing/rate-limit stay at the chat pipeline's middleware stack.

use axum::{
    Json,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use openproxy_compression::message_content_to_text;
use openproxy_core::routing::{self, RoutingPlan};
use openproxy_db::accounts as db_accounts;
use openproxy_types::CoreError;
use openproxy_types::ids::AccountId;
use serde::Serialize;
use std::sync::Arc;

use crate::{error::ApiError, middleware::auth::ParsedChatRequest, state::AppState};

/// Build the `/v1` sub-router containing only `POST /tokenize`.
///
/// `auth_middleware` is applied via `route_layer`, so a client without a valid
/// `Authorization` header gets 401 before reaching the handler — otherwise
/// unauthenticated requests would consume antigravity upstream quota via
/// `v1internal:countTokens` and expose per-account latency.
pub fn router(state: &crate::state::AppState) -> axum::Router<crate::state::AppState> {
    use axum::middleware;
    axum::Router::new().route(
        "/tokenize",
        axum::routing::post(tokenize)
            // Security (OP-03): rate limit + per-key/global concurrency cap.
            .route_layer(middleware::from_fn_with_state(
                state.clone(),
                crate::middleware::rate_limit::rate_limit_middleware,
            ))
            .route_layer(middleware::from_fn_with_state(
                state.clone(),
                crate::middleware::auth::auth_middleware,
            )),
    )
}

#[derive(Serialize)]
struct TokenizeResponse {
    model: String,
    prompt_tokens: i64,
    total_tokens: i64,
}

#[derive(Serialize)]
struct ErrorEnvelope<'a> {
    error: ErrorBody<'a>,
}

#[derive(Serialize)]
struct ErrorBody<'a> {
    code: &'a str,
    message: String,
}

struct ZeroizeOpenAiRequestGuard {
    req: openproxy_types::OpenAIRequest,
    zdr: bool,
}

impl Drop for ZeroizeOpenAiRequestGuard {
    fn drop(&mut self) {
        if self.zdr {
            openproxy_types::zdr::zeroize_openai_request(&mut self.req);
        }
    }
}

struct ZeroizeJsonGuard {
    value: serde_json::Value,
    zdr: bool,
}

impl Drop for ZeroizeJsonGuard {
    fn drop(&mut self) {
        if self.zdr {
            openproxy_types::zdr::zeroize_json_value(&mut self.value);
        }
    }
}

/// Handle `POST /v1/tokenize`: validate the body, resolve the model via
/// `routing::resolve` + `routing::expand_account_rotation`, then call
/// `antigravity::count_tokens` (501 for any other provider). Resolution, rotation
/// expansion and access-token decryption share one `spawn_blocking` — I/O SQLite
/// and AES-GCM are synchronous (AGENTS §4.3 forbids holding locks across `.await`).
pub async fn tokenize(
    State(s): State<AppState>,
    auth_ext: Option<axum::Extension<crate::middleware::auth::ValidatedApiToken>>,
    axum::Extension(parsed_req): axum::Extension<ParsedChatRequest>,
) -> Result<Response, ApiError> {
    let auth_token = auth_ext.map(|axum::Extension(t)| t);
    let is_zdr = auth_token.as_ref().is_some_and(|a| a.is_zdr());
    let req_guard = ZeroizeOpenAiRequestGuard {
        req: parsed_req.parsed.as_ref().clone(),
        zdr: is_zdr,
    };
    let req = &req_guard.req;
    if req.model.is_empty() {
        return Err(ApiError(CoreError::Validation("model is required".into())));
    }

    // Resolve routing + rotation + access_token decrypt in one spawn_blocking; the
    // reader guard is dropped before the future resolves (no `.await` under guard).
    let (provider_id, _account_id, model_id, access_token) = {
        let db_pool = Arc::clone(s.db_pool());
        let master_key = Arc::clone(s.master_key());
        let model = req.model.clone();
        tokio::task::spawn_blocking(move || -> Result<_, ApiError> {
            let r = db_pool.reader();
            let plan = routing::resolve(&r, &model)?;
            let RoutingPlan::Combo {
                combo_id, targets, ..
            } = plan
            else {
                return Err(ApiError(CoreError::model_not_found(
                    "<unknown>",
                    model.clone(),
                )));
            };
            if let Some(ref auth) = auth_token
                && combo_id.0 != openproxy_core::routing::SYNTHETIC_COMBO_ID
                && !auth.is_combo_allowed(combo_id.0)
            {
                return Err(ApiError(CoreError::Auth(
                    "combo not allowed for this key".into(),
                )));
            }
            let expanded = routing::expand_account_rotation(&r, targets)?;
            let target = expanded
                .into_iter()
                .find(|t| {
                    auth_token.as_ref().is_none_or(|auth| {
                        auth.is_provider_allowed(t.provider_id.as_str())
                            && auth.is_model_allowed(&model, Some(t.provider_id.as_str()))
                    })
                })
                .ok_or_else(|| {
                    if auth_token.is_some() {
                        ApiError(CoreError::Auth(
                            "provider or model not allowed for this key".into(),
                        ))
                    } else {
                        ApiError(CoreError::NoHealthyTargets(0))
                    }
                })?;
            let account_id: AccountId = target
                .account_id
                .ok_or_else(|| ApiError(CoreError::NoHealthyTargets(0)))?;
            let access_token =
                db_accounts::decrypt_access_token(&r, account_id, master_key.as_ref())?;
            Ok::<_, ApiError>((target.provider_id, account_id, model, access_token))
        })
        .await
        .map_err(|e| ApiError(CoreError::Internal(format!("join error: {e}"))))?
    }?;

    if provider_id.as_str() != "antigravity" {
        let body = ErrorEnvelope {
            error: ErrorBody {
                code: "not_implemented",
                message: format!(
                    "tokenize not supported for provider '{}'; only antigravity is wired",
                    provider_id.as_str()
                ),
            },
        };
        return Ok((StatusCode::NOT_IMPLEMENTED, Json(body)).into_response());
    }

    // Inner `:countTokens` body: the upstream accepts only `{"contents": [...]}`
    // and rejects `tools`/`tool_choice` today (spec GAP-3 §3.5).
    let inner_body = ZeroizeJsonGuard {
        value: serde_json::json!({
            "contents": req
                .messages
                .iter()
                .map(|m| serde_json::json!({
                    "role": m.role,
                    "parts": [{"text": message_content_to_text(m)}],
                }))
                .collect::<Vec<_>>(),
        }),
        zdr: is_zdr,
    };

    let total = openproxy_adapters::adapters::antigravity::count_tokens(
        s.upstream_client(),
        &access_token,
        &inner_body.value,
    )
    .await
    .map_err(|e| {
        ApiError(CoreError::UpstreamConnection(format!(
            "antigravity count_tokens: {e}"
        )))
    })?;

    Ok(Json(TokenizeResponse {
        model: model_id,
        prompt_tokens: total,
        total_tokens: total,
    })
    .into_response())
}

#[cfg(test)]
#[path = "../../tests/unit/handlers__tokenize.rs"]
mod tests;
