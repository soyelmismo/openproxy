//! HTTP handler modules.
//!
//! Each submodule is one cluster of axum handlers (`chat`, `models`, `admin`, `audio`).
//! The router in [`crate::router`] wires them up; shared concerns like
//! error mapping and state extraction live in [`crate::error`] and
//! [`crate::state`].

macro_rules! call_unary_executor {
    ($executor:path, $state:expr, $req:expr, $api_key_id:expr) => {
        $executor(
            $state.db_pool().as_ref(),
            $state.adapters().as_slice(),
            $state.upstream_client(),
            &$state.circuit_breaker(),
            $state.master_key().as_ref(),
            $req,
            $api_key_id,
        )
        .await
        .map_err(crate::error::ApiError)?
    };
}

macro_rules! with_unary_deps {
    ($state:expr, |$deps:ident| $call:expr) => {{
        let adapters_arc = $state.adapters();
        let circuit_breaker = $state.circuit_breaker();
        let $deps = openproxy_core::unary::UnaryDeps {
            db_pool: $state.db_pool().as_ref(),
            adapters: adapters_arc.as_slice(),
            upstream_client: $state.upstream_client(),
            circuit_breaker: &circuit_breaker,
            master_key: $state.master_key().as_ref(),
        };
        $call.await.map_err(crate::error::ApiError)?
    }};
}

pub mod admin;
pub mod audio;
pub mod chat;
#[cfg(feature = "payments")]
pub mod checkout_batch;
#[cfg(feature = "payments")]
pub mod credits_gateway;
#[cfg(feature = "payments")]
pub mod credits_qr;
#[cfg(feature = "payments")]
pub mod delivery_batch;
pub mod embeddings;
pub mod images;
pub mod messages;
pub mod models;
pub mod responses;
pub mod systemone;
pub mod tokenize;

#[cfg(test)]
#[path = "../../tests/unit/handlers__v1_throttle_tests.rs"]
mod v1_throttle_tests;

use crate::state::AppState;
use axum::routing::post;

/// Shared chat/messages endpoint wrapper with disconnect, rate limiting,
/// routing, and auth middlewares.
pub(crate) fn chat_endpoint<H, T>(
    state: &AppState,
    handler: H,
) -> axum::routing::MethodRouter<AppState>
where
    H: axum::handler::Handler<T, AppState>,
    T: 'static,
{
    post(handler)
        .route_layer(axum::middleware::from_fn(
            crate::disconnect::client_disconnect_middleware,
        ))
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::middleware::rate_limit::rate_limit_middleware,
        ))
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::middleware::routing::routing_middleware,
        ))
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::middleware::auth::auth_middleware,
        ))
}

/// Shared non-chat `/v1` router wrapper: header-only API-key auth (OP-02)
/// followed by per-key rate limiting and concurrency caps (OP-03).
pub(crate) fn apply_key_auth_and_rate_limit(
    state: &AppState,
    router: axum::Router<AppState>,
) -> axum::Router<AppState> {
    router
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::middleware::rate_limit::rate_limit_middleware,
        ))
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::middleware::auth::key_auth_middleware,
        ))
}

/// Assembles all public API sub-routers into the unified public API router under `/v1`.
pub fn public_api_routes(state: &AppState) -> axum::Router<AppState> {
    let v1_routes = axum::Router::new()
        .merge(models::router())
        .merge(messages::router(state))
        .merge(responses::router(state))
        .merge(embeddings::router(state))
        .merge(systemone::router(state))
        .merge(tokenize::router(state))
        .nest("/chat", chat::router(state))
        .nest("/audio", audio::router(state))
        .nest("/images", images::router(state));

    // The credit gateway (checkout/orders/QR) only exists with payments.
    #[cfg(feature = "payments")]
    let v1_routes = v1_routes.nest("/credits", credits_gateway::router(state));

    // Security (audit H-3): failed `/v1` authentications previously ran
    // through `authenticate` (SHA-256 + SQLite lookup per attempt) with no
    // throttle: the auth layer is the outermost route layer, so the per-IP
    // branch of `rate_limit_middleware` was unreachable pre-auth, and
    // `GET /v1/models` (in-handler auth) had no middleware at all. This
    // outermost layer counts 401s per client IP and blocks brute force.
    axum::Router::new()
        .nest("/v1", v1_routes)
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::middleware::auth_throttle::public_auth_throttle_middleware,
        ))
}
