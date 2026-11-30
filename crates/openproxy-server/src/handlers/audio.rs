//! `POST /v1/audio/transcriptions`, `POST /v1/audio/translations`, & `POST /v1/audio/speech` — OpenAI-compatible Audio endpoints.
//!
//! This is a *standalone* handler that delegates resolution, dispatch,
//! and usage recording to [`openproxy_core::audio`].

use axum::{
    Json,
    extract::{Multipart, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::Response,
};
use openproxy_core::audio::{
    AudioEndpointKind, ParsedAudioBody, SpeechRequest, execute_speech, execute_transcribe,
};
use openproxy_types::CoreError;

use crate::{error::ApiError, middleware::auth::authenticate_and_authorize_model, state::AppState};

pub fn router(state: &crate::state::AppState) -> axum::Router<AppState> {
    axum::Router::new()
        .route("/transcriptions", axum::routing::post(transcribe))
        .route("/translations", axum::routing::post(translate))
        .route("/speech", axum::routing::post(speech))
        // Security (OP-02): header-only auth BEFORE the Multipart/Json extractor
        // buffers the audio body (pre-auth 32 MiB buffering per request).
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

/// `POST /v1/audio/transcriptions`.
pub async fn transcribe(
    State(state): State<AppState>,
    headers: HeaderMap,
    multipart: Multipart,
) -> Result<Response, ApiError> {
    handle_audio_multipart(state, headers, multipart, AudioEndpointKind::Transcription).await
}

/// `POST /v1/audio/translations`.
pub async fn translate(
    State(state): State<AppState>,
    headers: HeaderMap,
    multipart: Multipart,
) -> Result<Response, ApiError> {
    handle_audio_multipart(state, headers, multipart, AudioEndpointKind::Translation).await
}

/// `POST /v1/audio/speech`.
fn validate_speech_request(req: &SpeechRequest) -> Result<(), ApiError> {
    if req.model.trim().is_empty() {
        return Err(ApiError(CoreError::Validation(
            "missing 'model' field in request body".into(),
        )));
    }
    if req.input.trim().is_empty() {
        return Err(ApiError(CoreError::Validation(
            "input cannot be empty".into(),
        )));
    }
    if req.voice.trim().is_empty() {
        return Err(ApiError(CoreError::Validation(
            "missing 'voice' field in request body".into(),
        )));
    }
    if let Some(speed) = req.speed
        && (!speed.is_finite() || !(0.25..=4.0).contains(&speed))
    {
        return Err(ApiError(CoreError::Validation(
            "speed must be between 0.25 and 4.0".into(),
        )));
    }
    if let Some(ref fmt) = req.response_format
        && !matches!(
            fmt.as_str(),
            "mp3" | "opus" | "aac" | "flac" | "wav" | "pcm"
        )
    {
        return Err(ApiError(CoreError::Validation(format!(
            "unsupported response_format '{fmt}'; expected one of mp3, opus, aac, flac, wav, pcm"
        ))));
    }
    if let Some(ref stream_fmt) = req.stream_format {
        match stream_fmt.as_str() {
            "audio" => {}
            "sse" => {
                return Err(ApiError(CoreError::Validation(
                    "stream_format='sse' is not supported on /v1/audio/speech".into(),
                )));
            }
            other => {
                return Err(ApiError(CoreError::Validation(format!(
                    "unsupported stream_format '{other}'; expected 'audio'"
                ))));
            }
        }
    }
    Ok(())
}

pub async fn speech(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<SpeechRequest>,
) -> Result<Response, ApiError> {
    validate_speech_request(&req)?;

    let api_key_id = authenticate_and_authorize_model(&state, &headers, &req.model).await?;

    let response = call_unary_executor!(execute_speech, state, req, api_key_id);

    Ok(build_audio_response(
        response.status_code,
        &response.content_type,
        response.body_bytes,
    ))
}

async fn handle_audio_multipart(
    state: AppState,
    headers: HeaderMap,
    multipart: Multipart,
    endpoint: AudioEndpointKind,
) -> Result<Response, ApiError> {
    // 1. Parse the multipart body.
    let parsed_body = parse_multipart_body(multipart, endpoint).await?;

    // 2. Authenticate & authorize model (chat scope + combo check).
    let api_key_id =
        authenticate_and_authorize_model(&state, &headers, &parsed_body.model_name).await?;

    // 3. Delegate resolution, multi-target dispatch, and usage recording to core::audio.
    let response = call_unary_executor!(execute_transcribe, state, parsed_body, api_key_id);

    Ok(build_audio_response(
        response.status_code,
        &response.content_type,
        response.body_bytes,
    ))
}

struct AudioMultipartAccumulator {
    endpoint: AudioEndpointKind,
    model_name: String,
    file_bytes: Option<bytes::Bytes>,
    file_name: String,
    file_content_type: String,
    form_fields: Vec<(String, String)>,
}

impl AudioMultipartAccumulator {
    fn new(endpoint: AudioEndpointKind) -> Self {
        Self {
            endpoint,
            model_name: String::new(),
            file_bytes: None,
            file_name: String::from("audio"),
            file_content_type: String::from("application/octet-stream"),
            form_fields: Vec::new(),
        }
    }

    async fn process_field(&mut self, field: axum::extract::multipart::Field<'_>) {
        let name = field.name().unwrap_or("").to_string();
        match name.as_str() {
            "model" => {
                self.model_name = field.text().await.unwrap_or_default();
            }
            "file" => {
                self.file_name = field.file_name().unwrap_or("audio").to_string();
                self.file_content_type = field
                    .content_type()
                    .unwrap_or("application/octet-stream")
                    .to_string();
                self.file_bytes = Some(field.bytes().await.unwrap_or_default());
            }
            "stream" => {
                let value = field.text().await.unwrap_or_default();
                if value.trim().eq_ignore_ascii_case("true") || value.trim() == "1" {
                    // Reject SSE streaming explicitly rather than buffering an SSE stream
                    // behind a unary response.
                    self.form_fields.push((name, value));
                } else {
                    self.form_fields.push((name, value));
                }
            }
            _ => {
                let value = field.text().await.unwrap_or_default();
                self.form_fields.push((name, value));
            }
        }
    }

    fn finish(self) -> Result<ParsedAudioBody, ApiError> {
        let file_bytes = self.file_bytes.ok_or_else(|| {
            ApiError(CoreError::Validation(
                "missing 'file' part in multipart body".into(),
            ))
        })?;
        if file_bytes.is_empty() {
            return Err(ApiError(CoreError::Validation(
                "empty 'file' part in multipart body".into(),
            )));
        }
        if self.model_name.is_empty() {
            return Err(ApiError(CoreError::Validation(
                "missing 'model' field in multipart body".into(),
            )));
        }
        if self.form_fields.iter().any(|(k, v)| {
            k == "stream" && (v.trim().eq_ignore_ascii_case("true") || v.trim() == "1")
        }) {
            return Err(ApiError(CoreError::Validation(
                "stream=true is not supported on audio transcription/translation endpoints".into(),
            )));
        }
        Ok(ParsedAudioBody {
            endpoint: self.endpoint,
            model_name: self.model_name,
            file_bytes,
            file_name: self.file_name,
            file_content_type: self.file_content_type,
            form_fields: self.form_fields,
        })
    }
}

async fn parse_multipart_body(
    mut multipart: Multipart,
    endpoint: AudioEndpointKind,
) -> Result<ParsedAudioBody, ApiError> {
    let mut acc = AudioMultipartAccumulator::new(endpoint);
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| ApiError(CoreError::Validation(format!("multipart parse: {e}"))))?
    {
        acc.process_field(field).await;
    }
    acc.finish()
}

fn build_audio_response(status_code: u16, content_type: &str, body: bytes::Bytes) -> Response {
    let mut builder = Response::builder()
        .status(StatusCode::from_u16(status_code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR));
    if let Ok(v) = HeaderValue::from_str(content_type) {
        builder = builder.header(axum::http::header::CONTENT_TYPE, v);
    }
    builder
        .body(axum::body::Body::from(body))
        .unwrap_or_else(|_| {
            let mut res = Response::new(axum::body::Body::empty());
            *res.status_mut() = StatusCode::INTERNAL_SERVER_ERROR;
            res
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speech_request_deserializes_all_openai_fields() {
        let json = r#"{
            "model": "gpt-4o-mini-tts",
            "input": "Hello world",
            "voice": "coral",
            "response_format": "wav",
            "speed": 1.25,
            "instructions": "Speak cheerfully"
        }"#;
        let req: SpeechRequest = serde_json::from_str(json).expect("valid speech request");
        assert_eq!(req.model, "gpt-4o-mini-tts");
        assert_eq!(req.input, "Hello world");
        assert_eq!(req.voice, "coral");
        assert_eq!(req.response_format.as_deref(), Some("wav"));
        assert_eq!(req.speed, Some(1.25));
        assert_eq!(req.instructions.as_deref(), Some("Speak cheerfully"));
        assert!(req.stream_format.is_none());
    }

    #[test]
    fn speech_validation_rejects_invalid_fields_and_sse_stream_format() {
        let base = SpeechRequest {
            model: "gpt-4o-mini-tts".into(),
            input: "Hello".into(),
            voice: "alloy".into(),
            response_format: None,
            speed: None,
            instructions: None,
            stream_format: None,
        };
        assert!(validate_speech_request(&base).is_ok());

        let mut sse = base.clone();
        sse.stream_format = Some("sse".into());
        assert!(validate_speech_request(&sse).is_err());

        let mut audio_stream = base.clone();
        audio_stream.stream_format = Some("audio".into());
        assert!(validate_speech_request(&audio_stream).is_ok());

        let mut bad_speed = base.clone();
        bad_speed.speed = Some(5.0);
        assert!(validate_speech_request(&bad_speed).is_err());

        let mut bad_fmt = base;
        bad_fmt.response_format = Some("ogg".into());
        assert!(validate_speech_request(&bad_fmt).is_err());
    }

    #[test]
    fn multipart_accumulator_accepts_translation_and_rejects_stream_true() {
        let mut acc = AudioMultipartAccumulator::new(AudioEndpointKind::Translation);
        acc.model_name = "whisper-1".into();
        acc.file_bytes = Some(bytes::Bytes::from_static(b"RIFFdata"));
        acc.form_fields.push(("prompt".into(), "translate".into()));
        let parsed = acc
            .finish()
            .expect("translation without stream=true should succeed");
        assert_eq!(parsed.endpoint, AudioEndpointKind::Translation);

        let mut acc_stream = AudioMultipartAccumulator::new(AudioEndpointKind::Transcription);
        acc_stream.model_name = "whisper-1".into();
        acc_stream.file_bytes = Some(bytes::Bytes::from_static(b"RIFFdata"));
        acc_stream
            .form_fields
            .push(("stream".into(), "true".into()));
        assert!(acc_stream.finish().is_err());
    }

    #[tokio::test]
    async fn audio_router_wires_transcriptions_translations_and_speech() {
        use axum::{
            body::Body,
            http::{Method, Request},
        };
        use tower::ServiceExt;

        let dir = openproxy_db::testing::TempDir::new("audio-router-test").expect("mkdir");
        let pool = std::sync::Arc::new(
            openproxy_db::DbPool::open(&dir.join("audio-router.db")).expect("open"),
        );
        {
            let mut w = pool.writer();
            openproxy_db::migrations::run(&mut w).expect("migrations");
        }
        let mk = openproxy_db::MasterKey::generate().unwrap();
        let adapters = std::sync::Arc::new(parking_lot::RwLock::new(std::sync::Arc::new(
            openproxy_adapters::adapters::builtin_adapters(),
        )));
        let state = crate::state::AppState::for_test(
            openproxy_core::AppConfig::default(),
            pool,
            std::sync::Arc::new(mk),
            adapters,
        );
        let app = router(&state).with_state(state.clone());

        // Unauthenticated requests hit key_auth_middleware -> 401 (proves route exists, not 404).
        for path in ["/transcriptions", "/translations", "/speech"] {
            let req = Request::builder()
                .method(Method::POST)
                .uri(path)
                .body(Body::empty())
                .unwrap();
            let resp = app.clone().oneshot(req).await.unwrap();
            assert_eq!(
                resp.status(),
                StatusCode::UNAUTHORIZED,
                "path {path} should be routed"
            );
        }
    }
}
