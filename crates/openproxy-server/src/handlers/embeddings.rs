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
    axum::Router::new()
        .route("/embeddings", axum::routing::post(create_embeddings))
        // Security (OP-02): header-only auth BEFORE the Json extractor buffers
        // the request body — an unauthenticated client used to be able to pin
        // up to 32 MiB per request in RAM (multiplied by concurrency).
        // Security (OP-03): rate limit + per-key concurrency cap.
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::middleware::rate_limit::rate_limit_middleware,
        ))
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::middleware::auth::key_auth_middleware,
        ))
}

/// `POST /v1/embeddings`.
pub async fn create_embeddings(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<EmbeddingRequest>,
) -> Result<Response, ApiError> {
    validate_embedding_request(&req).map_err(ApiError)?;

    let api_key_id =
        crate::middleware::auth::authenticate_and_authorize_model(&state, &headers, &req.model)
            .await?;

    let response = execute_embeddings(
        openproxy_core::embeddings::UnaryDeps {
            db_pool: state.db_pool().as_ref(),
            adapters: state.adapters().as_slice(),
            upstream_client: state.upstream_client(),
            circuit_breaker: &state.circuit_breaker(),
            master_key: state.master_key().as_ref(),
        },
        req,
        api_key_id,
        state.is_recording(),
    )
    .await
    .map_err(crate::error::ApiError)?;

    Ok(Json(response).into_response())
}

fn validate_embedding_request(req: &EmbeddingRequest) -> Result<(), CoreError> {
    if req.input.is_empty() {
        return Err(CoreError::Validation("input cannot be empty".into()));
    }
    if let Some(fmt) = req.encoding_format.as_deref() {
        if fmt != "float" && fmt != "base64" {
            return Err(CoreError::Validation(format!(
                "encoding_format must be 'float' or 'base64', got '{fmt}'"
            )));
        }
    }
    if req.dimensions == Some(0) {
        return Err(CoreError::Validation(
            "dimensions must be greater than 0".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use openproxy_types::embeddings::EmbeddingInput;

    fn sample_req() -> EmbeddingRequest {
        EmbeddingRequest {
            model: "text-embedding-3-small".into(),
            input: EmbeddingInput::Single("hello".into()),
            encoding_format: None,
            dimensions: None,
            user: None,
        }
    }

    #[test]
    fn test_validate_embedding_request_accepts_valid_formats() {
        for fmt in [None, Some("float".to_string()), Some("base64".to_string())] {
            let mut req = sample_req();
            req.encoding_format = fmt;
            assert!(validate_embedding_request(&req).is_ok());
        }
    }

    #[test]
    fn test_validate_embedding_request_rejects_invalid_encoding_format() {
        let mut req = sample_req();
        req.encoding_format = Some("int8".to_string());
        let err = validate_embedding_request(&req).unwrap_err();
        assert!(err.to_string().contains("encoding_format"));
    }

    #[test]
    fn test_validate_embedding_request_rejects_zero_dimensions() {
        let mut req = sample_req();
        req.dimensions = Some(0);
        let err = validate_embedding_request(&req).unwrap_err();
        assert!(err.to_string().contains("dimensions"));
    }
}
