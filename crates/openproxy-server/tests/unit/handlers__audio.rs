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
