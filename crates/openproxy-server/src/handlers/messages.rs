use axum::{extract::State, http::HeaderMap, response::IntoResponse};
use bytes::BufMut;
use openproxy_pipeline::translation::{OpenAIToAnthropicSseStream, openai_response_to_anthropic};
use openproxy_types::TargetFormat;

use crate::{
    disconnect::CancelWatch, error::ApiError, middleware::auth::ParsedChatRequest, state::AppState,
};

pub fn router(state: &AppState) -> axum::Router<AppState> {
    axum::Router::new().route("/messages", super::chat_endpoint(state, anthropic_messages))
}

pub async fn anthropic_messages(
    State(state): State<AppState>,
    headers: HeaderMap,
    cancel_watch: Option<axum::Extension<CancelWatch>>,
    axum::Extension(parsed_req): axum::Extension<ParsedChatRequest>,
    crate::extractors::ValidatedToken(auth_token): crate::extractors::ValidatedToken,
    axum::Extension(resolved_route): axum::Extension<crate::middleware::routing::ResolvedRoute>,
) -> Result<axum::response::Response, ApiError> {
    let (pipeline, prepared) = super::chat::prepare_chat_pipeline(
        &state,
        &headers,
        cancel_watch,
        auth_token,
        resolved_route,
        parsed_req.bytes,
    );

    if prepared.req.openai_request.stream {
        super::chat::handle_translated_streaming_response(
            pipeline,
            prepared,
            TargetFormat::Anthropic,
            "msg",
            OpenAIToAnthropicSseStream::new,
        )
        .await
    } else {
        let is_zdr = prepared.req.zdr;
        let (final_response, _, _) = super::chat::run_sync_pipeline(
            pipeline,
            prepared.req,
            prepared.done_tx,
            "anthropic_messages",
        )
        .await?;
        let mut body_value = match final_response {
            Some(resp) => {
                let mut anthropic_resp = openai_response_to_anthropic(resp);
                let val = serde_json::to_value(&anthropic_resp).unwrap_or_else(|e| {
                    let err = ApiError(openproxy_types::CoreError::Internal(e.to_string()));
                    serde_json::json!({"error": {"message": err.sanitized_message()}})
                });
                if is_zdr {
                    zeroize_anthropic_response(&mut anthropic_resp);
                }
                val
            }
            None => serde_json::json!({"error": {"message": "no response"}}),
        };
        if is_zdr {
            let mut buf = bytes::BytesMut::with_capacity(1024).writer();
            let serialize_res = serde_json::to_writer(&mut buf, &body_value);
            openproxy_types::zdr::zeroize_json_value(&mut body_value);
            return match serialize_res {
                Ok(()) => Ok((
                    [(axum::http::header::CONTENT_TYPE, "application/json")],
                    buf.into_inner().freeze(),
                )
                    .into_response()),
                Err(e) => {
                    let err = ApiError(openproxy_types::CoreError::Internal(e.to_string()));
                    Ok(axum::Json(
                        serde_json::json!({"error": {"message": err.sanitized_message()}}),
                    )
                    .into_response())
                }
            };
        }
        Ok(axum::Json(body_value).into_response())
    }
}

fn zeroize_anthropic_response(resp: &mut openproxy_pipeline::translation::AnthropicResponse) {
    openproxy_types::zdr::zeroize_string(&mut resp.id);
    openproxy_types::zdr::zeroize_string(&mut resp.response_type);
    openproxy_types::zdr::zeroize_string(&mut resp.role);
    for block in &mut resp.content {
        openproxy_types::zdr::zeroize_json_value(block);
    }
    resp.content.clear();
    openproxy_types::zdr::zeroize_string(&mut resp.model);
    if let Some(mut reason) = resp.stop_reason.take() {
        openproxy_types::zdr::zeroize_string(&mut reason);
    }
}
