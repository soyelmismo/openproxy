//! `POST /v1/systemone` — System One (Jev / Laya) protocol public entry point.
//!
//! Delegates routing resolution, credential decryption, upstream dispatch,
//! and usage recording to [`openproxy_core::systemone::execute_system_one`].

use axum::{
    Extension, Json,
    extract::State,
    http::HeaderMap,
    response::{IntoResponse, Response},
};
use openproxy_core::systemone::execute_system_one_with_zdr;
use openproxy_types::{CoreError, ids::RequestId, systemone::SystemOneRequest};

use crate::{error::ApiError, state::AppState};

pub fn router(state: &crate::state::AppState) -> axum::Router<AppState> {
    super::apply_key_auth_and_rate_limit(
        state,
        axum::Router::new().route("/systemone", axum::routing::post(handle_system_one)),
    )
}

/// `POST /v1/systemone`.
pub async fn handle_system_one(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    headers: HeaderMap,
    Json(req): Json<SystemOneRequest>,
) -> Result<Response, ApiError> {
    if req.questions.is_empty() {
        return Err(ApiError(CoreError::Validation(
            "questions cannot be empty".into(),
        )));
    }

    let model_name = req.model.as_deref().unwrap_or("jev-latest");
    let (api_key_id, is_zdr) = crate::middleware::auth::authenticate_and_authorize_model_with_zdr(
        &state, &headers, model_name,
    )
    .await?;

    let response = with_unary_deps!(state, |deps| {
        execute_system_one_with_zdr(
            deps,
            req,
            api_key_id,
            state.is_recording() && !is_zdr,
            request_id,
            is_zdr,
        )
    });

    Ok(Json(response).into_response())
}
