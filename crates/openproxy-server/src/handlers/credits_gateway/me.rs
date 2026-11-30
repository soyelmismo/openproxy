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
/// aligned with `admin/auth.rs` so `read`/`analytics` client keys work too.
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
        &["chat", "manage", "analytics", "read"],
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

/// The key's current plan: name, leveraged credit, remaining balance and the
/// lot's expiry. `plan` is null when the key has no tier assigned.
pub(super) async fn me_plan(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let key_id = match me_key_id(&state, &headers).await {
        Ok(k) => k,
        Err(resp) => return resp,
    };
    let plan = match state
        .db_pool()
        .spawn_read(move |r| openproxy_core::api_key_quotas::plan_status(r, key_id))
        .await
    {
        Ok(p) => p,
        Err(e) => return core_failure("me_plan", e),
    };
    Json(json!({ "plan": plan })).into_response()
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
