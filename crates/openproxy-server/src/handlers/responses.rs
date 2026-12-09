//! `POST /v1/responses` — the Responses-protocol public entry point.
//!
//! Spec §3.3 contract: parse the JSON as a [`ResponsesRequest`], translate to
//! internal [`OpenAIRequest`](openproxy_types::OpenAIRequest) (the pipeline's
//! lingua franca), resolve the route through the same middlewares as
//! `/v1/chat/completions`, drive the standard [`Pipeline`] path and return a
//! Responses-shaped (not chat-completion-shaped) response.
//!
//! Full spec in `docs/specs/antigravity-gaps-p2.md` §3 (GAP-2).

use axum::{Router, extract::State, http::HeaderMap};

use crate::{
    disconnect::CancelWatch, error::ApiError, extractors::ValidatedToken,
    middleware::auth::ParsedChatRequest, middleware::routing::ResolvedRoute, state::AppState,
};

/// Same middleware stack as `chat_endpoint`: client_disconnect + rate_limit +
/// auth + routing. `auth_middleware` detects `/v1/responses` and translates the
/// Responses body into a `ParsedChatRequest` so routing resolves correctly.
pub fn router(state: &AppState) -> Router<AppState> {
    Router::new().route(
        "/responses",
        super::chat_endpoint(state, responses_completions),
    )
}

pub async fn responses_completions(
    State(state): State<AppState>,
    headers: HeaderMap,
    cancel_watch: Option<axum::Extension<CancelWatch>>,
    ValidatedToken(auth_token): ValidatedToken,
    axum::Extension(mut parsed_req): axum::Extension<ParsedChatRequest>,
    axum::Extension(resolved_route): axum::Extension<ResolvedRoute>,
) -> Result<axum::response::Response, ApiError> {
    let (pipeline, prepared) = super::chat::prepare_chat_pipeline(
        &state,
        &headers,
        cancel_watch,
        auth_token,
        resolved_route,
        parsed_req.take_bytes(),
    );

    if prepared.req.openai_request.stream {
        return super::chat::handle_translated_streaming_response(
            pipeline,
            prepared,
            openproxy_types::TargetFormat::Responses,
            "resp",
            openproxy_pipeline::translation::OpenAIToResponsesSseStream::new,
        )
        .await;
    }
    crate::handlers::chat::handle_sync_response_responses(pipeline, prepared.req, prepared.done_tx)
        .await
}

#[cfg(test)]
#[path = "../../tests/unit/handlers__responses.rs"]
mod tests;
