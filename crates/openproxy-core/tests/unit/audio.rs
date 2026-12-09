use super::*;

#[test]
fn test_generate_test_speech_wav_valid_riff_pcm() {
    let wav = generate_test_speech_wav();
    assert!(wav.len() > 44);
    assert_eq!(&wav[0..4], b"RIFF");
    assert_eq!(&wav[8..12], b"WAVE");
    assert_eq!(&wav[12..16], b"fmt ");

    let channels = u16::from_le_bytes([wav[22], wav[23]]);
    let sample_rate = u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]);
    let bits_per_sample = u16::from_le_bytes([wav[34], wav[35]]);

    assert_eq!(channels, 1);
    assert_eq!(sample_rate, 16000);
    assert_eq!(bits_per_sample, 16);
    assert_eq!(&wav[36..40], b"data");
}

#[test]
fn audio_endpoint_kind_default_and_variants() {
    assert_eq!(
        AudioEndpointKind::default(),
        AudioEndpointKind::Transcription
    );
    assert_ne!(
        AudioEndpointKind::Transcription,
        AudioEndpointKind::Translation
    );
}

#[test]
fn parsed_audio_body_preserves_translation_endpoint() {
    let body = ParsedAudioBody {
        endpoint: AudioEndpointKind::Translation,
        model_name: "whisper-1".to_string(),
        file_bytes: Bytes::from_static(b"RIFFdata"),
        file_name: "clip.wav".to_string(),
        file_content_type: "audio/wav".to_string(),
        form_fields: vec![("response_format".to_string(), "json".to_string())],
    };
    assert_eq!(body.endpoint, AudioEndpointKind::Translation);
    assert_eq!(body.model_name, "whisper-1");
    assert_eq!(body.file_name, "clip.wav");
}

#[test]
fn zdr_zeroize_parsed_audio_body_wipes_bytes_name_and_fields() {
    let mut body = ParsedAudioBody {
        endpoint: AudioEndpointKind::Transcription,
        model_name: "whisper-1".to_string(),
        file_bytes: Bytes::from(b"sensitive-audio-payload".to_vec()),
        file_name: "secret_recording.wav".to_string(),
        file_content_type: "audio/wav".to_string(),
        form_fields: vec![("prompt".to_string(), "confidential transcript".to_string())],
    };
    zeroize_parsed_audio_body(&mut body);
    assert!(body.file_name.is_empty());
    assert!(body.form_fields.is_empty());
    assert!(body.file_bytes.is_empty());
}

#[test]
fn zdr_zeroize_speech_request_wipes_input_and_instructions() {
    let mut req = SpeechRequest {
        model: "tts-1".to_string(),
        input: "private spoken message".to_string(),
        voice: "alloy".to_string(),
        response_format: Some("mp3".to_string()),
        speed: None,
        instructions: Some("speak softly".to_string()),
        stream_format: None,
    };
    zeroize_speech_request(&mut req);
    assert!(req.input.is_empty());
    assert_eq!(req.instructions.as_deref(), Some(""));
}
