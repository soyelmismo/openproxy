//! Self-service `/v1/credits/me/*` surface (Bearer = the buyer's own key).

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::json;

use super::{CheckoutOrderBody, core_failure, create_order_impl, gateway_error};
use crate::state::AppState;
use openproxy_types::ids::ApiKeyId;

/// Resolve the key making a `/me` call. Accepts the key's own Bearer token
/// (the same one used for chat) with any buyer-visible scope: a buyer never
/// needs an admin session to see their own plan or buy one. The scope list is
/// aligned with `admin/auth.rs` so `analytics` client keys work too.
pub(super) async fn me_key_id(state: &AppState, headers: &HeaderMap) -> Result<ApiKeyId, Response> {
    let Some(token) = crate::middleware::auth::extract_bearer_or_api_key_token(headers) else {
        return Err(gateway_error(
            StatusCode::UNAUTHORIZED,
            "missing_key",
            "pass your API key as Authorization: Bearer <key>",
        ));
    };
    match crate::middleware::auth::verify_key_credentials_any_scope(
        state,
        token,
        &["chat", "manage", "analytics"],
    )
    .await
    {
        Ok(key) => Ok(key.id),
        Err(e) => {
            tracing::warn!(error = %e, "credits /me api key verification failed");
            Err(gateway_error(
                StatusCode::UNAUTHORIZED,
                "invalid_key",
                "invalid api key",
            ))
        }
    }
}

/// POST /v1/credits/me/rotate — self-service rotation of a leaked credential
/// (Bearer = the key being rotated). Keeps the key id, so plan, balance,
/// quotas and expiry all survive; the old plaintext stops working at once.
/// Anyone holding the CURRENT key can rotate it — that is the point: rotate
/// immediately on suspicion, the leaked copy dies. The new plaintext rides
/// once in a no-store response.
pub(super) async fn me_rotate_key(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let key_id = match me_key_id(&state, &headers).await {
        Ok(k) => k,
        Err(resp) => return resp,
    };
    let rotated = state
        .db_pool()
        .spawn_write(move |w| openproxy_core::api_keys::regenerate(w, key_id))
        .await;
    let (row, plaintext) = match rotated {
        Ok(v) => v,
        Err(e) => return core_failure("me.rotate", e),
    };
    // ROOT FIX (stale-credential window, audit A4-02): the api-key cache
    // kept the OLD hash valid for up to 60 s after rotation, so a stolen
    // key kept authenticating (and buying) right through the rotation that
    // was supposed to kill it. Drop the cache the same second, exactly like
    // the admin regenerate endpoint does.
    state.invalidate_api_key_cache(None);
    Json(json!({
        "rotated": true,
        "api_key_id": row.id.0,
        "key": plaintext,
        "prefix": row.key_prefix,
        "warning": "The previous key stopped working at once. Store the new key now — it is shown once.",
    }))
    .into_response()
}

#[derive(Debug, serde::Deserialize)]
pub(super) struct OverflowBody {
    enabled: bool,
}

/// The key's current plan, split balances (plan vs PAYG), and overflow flag.
/// `plan` is null when the key has no tier assigned.
pub(super) async fn me_plan(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let key_id = match me_key_id(&state, &headers).await {
        Ok(k) => k,
        Err(resp) => return resp,
    };
    let (plan, balance) = match state
        .db_pool()
        .spawn_read(move |r| {
            let plan = openproxy_core::api_key_quotas::plan_status(r, key_id)?;
            let balance = openproxy_core::credits::ledger::balance_view(r, key_id)?;
            Ok::<_, openproxy_types::CoreError>((plan, balance))
        })
        .await
    {
        Ok(v) => v,
        Err(e) => return core_failure("me_plan", e),
    };
    Json(json!({
        "plan": plan,
        "balance_usd": balance.balance_usd,
        "plan_balance_usd": balance.plan_balance_usd,
        "payg_balance_usd": balance.payg_balance_usd,
        "payg_overflow_enabled": balance.payg_overflow_enabled,
    }))
    .into_response()
}

/// PATCH / POST /v1/credits/me/overflow — self-service opt-in toggle allowing
/// a subscription key to fall back to its PAYG balance when plan quotas fill.
pub(super) async fn me_set_overflow(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<OverflowBody>,
) -> Response {
    let key_id = match me_key_id(&state, &headers).await {
        Ok(k) => k,
        Err(resp) => return resp,
    };
    let enabled = body.enabled;
    match state
        .db_pool()
        .spawn_write(move |w| {
            openproxy_core::credits::ledger::set_payg_overflow_enabled(w, key_id, enabled)
        })
        .await
    {
        Ok(true) => Json(json!({ "payg_overflow_enabled": enabled })).into_response(),
        Ok(false) => gateway_error(StatusCode::NOT_FOUND, "unknown_key", "api key not found"),
        Err(e) => core_failure("me.overflow", e),
    }
}

/// Buy (or renew) a plan for the calling key.
pub(super) async fn me_buy_plan(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<CheckoutOrderBody>,
) -> Response {
    let key_id = match me_key_id(&state, &headers).await {
        Ok(k) => k,
        Err(resp) => return resp,
    };
    let mut order_req = req;
    order_req.mint_new_key = None;
    order_req.key_id = Some(key_id.0);
    create_order_impl(state, &headers, order_req, Some(key_id)).await
}

#[cfg(test)]
#[path = "../../../tests/unit/handlers__credits_gateway__me.rs"]
mod tests;
