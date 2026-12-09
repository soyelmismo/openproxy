//! `POST /v1/embeddings` — OpenAI-compatible embeddings endpoint.
//!
//! Delegates routing resolution, credential decryption, upstream dispatch,
//! and usage recording to [`openproxy_core::embeddings::execute_embeddings`].

use axum::{
    Json,
    extract::State,
    http::HeaderMap,
    response::{IntoResponse, Response},
};
use openproxy_core::embeddings::execute_embeddings;
use openproxy_types::{CoreError, embeddings::EmbeddingRequest};

use crate::{error::ApiError, state::AppState};

pub fn router(state: &crate::state::AppState) -> axum::Router<AppState> {
    super::apply_key_auth_and_rate_limit(
        state,
        axum::Router::new().route("/embeddings", axum::routing::post(create_embeddings)),
    )
}

/// `POST /v1/embeddings`.
pub async fn create_embeddings(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<EmbeddingRequest>,
) -> Result<Response, ApiError> {
    validate_embedding_request(&req).map_err(ApiError)?;

    let (api_key_id, is_zdr) = crate::middleware::auth::authenticate_and_authorize_model_with_zdr(
        &state, &headers, &req.model,
    )
    .await?;

    let response = with_unary_deps!(state, |deps| {
        execute_embeddings(
            deps,
            req,
            api_key_id,
            state.is_recording() && !is_zdr,
            is_zdr,
        )
    });

    Ok(Json(response).into_response())
}

fn validate_embedding_request(req: &EmbeddingRequest) -> Result<(), CoreError> {
    if req.input.is_empty() {
        return Err(CoreError::Validation("input cannot be empty".into()));
    }
    if let Some(fmt) = req.encoding_format.as_deref()
        && fmt != "float"
        && fmt != "base64"
    {
        return Err(CoreError::Validation(format!(
            "encoding_format must be 'float' or 'base64', got '{fmt}'"
        )));
    }
    if req.dimensions == Some(0) {
        return Err(CoreError::Validation(
            "dimensions must be greater than 0".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
#[path = "../../tests/unit/handlers__embeddings.rs"]
mod tests;
