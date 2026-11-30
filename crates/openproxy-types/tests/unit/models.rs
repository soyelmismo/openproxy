use super::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[test]
fn test_publish_models_refreshed() {
    let called = Arc::new(AtomicBool::new(false));
    let called_clone = Arc::clone(&called);

    let _ = MODELS_REFRESHED_PUBLISHER.set(Box::new(move |event: ModelsRefreshedEvent| {
        called_clone.store(true, Ordering::SeqCst);
        assert_eq!(event.provider_id.as_str(), "test-provider");
        assert_eq!(event.models_refreshed, 5);
        assert_eq!(event.new_model_ids, vec!["m1".to_string()]);
        assert_eq!(event.models_activated, 2);
    }));

    let event = ModelsRefreshedEvent {
        provider_id: ProviderId::new("test-provider"),
        models_refreshed: 5,
        new_model_ids: vec!["m1".to_string()],
        models_activated: 2,
    };

    publish_models_refreshed(event);
    assert!(called.load(Ordering::SeqCst));
}

#[test]
fn test_model_kind_and_modality_flags() {
    let mut m = Model {
        model_type: "chat".into(),
        ..Default::default()
    };
    assert_eq!(m.kind(), ModelKind::Chat);

    m.model_type = "embedding".into();
    assert_eq!(m.kind(), ModelKind::Embedding);

    m.model_type = "decision".into();
    assert_eq!(m.kind(), ModelKind::Decision);
    assert_eq!(m.kind().as_str(), "decision");

    m.input_modalities_json = Some("[\"text\", \"image\"]".into());
    let in_mod = m.input_modalities();
    assert!(in_mod.has_text());
    assert!(in_mod.has_image());
    assert!(!in_mod.has_audio());
    assert!(!in_mod.has_video());

    let json_str = in_mod.to_json_string();
    assert!(json_str.contains("\"text\""));
    assert!(json_str.contains("\"image\""));

    let summary = m.to_summary();
    assert_eq!(summary.model_type.as_ref(), "decision");
}

#[test]
fn test_model_serde_compatibility() {
    let m = Model {
        row_id: ModelRowId(42),
        provider_id: ProviderId::new("openai"),
        model_id: ModelId::new("gpt-4o"),
        display_name: Some("GPT-4o".into()),
        discovered_at: "2026-01-01T00:00:00Z".into(),
        expires_at: None,
        timeout_overrides_json: None,
        last_test_at: None,
        context_length: Some(128000),
        max_output_tokens: Some(4096),
        capabilities_json: Some("{\"reasoning\":true}".into()),
        family: Some("gpt".into()),
        model_type: "chat".into(),
        input_modalities_json: Some("[\"text\"]".into()),
        output_modalities_json: Some("[\"text\"]".into()),
        last_test_status: Some(200),
        target_format: TargetFormat::Openai,
        client_profile: None,
        active: true,
        custom: false,
        manually_disabled_at: None,
    };

    let json = serde_json::to_string(&m).unwrap();
    let deserialized: Model = serde_json::from_str(&json).unwrap();
    assert_eq!(deserialized.row_id.0, 42);
    assert_eq!(deserialized.provider_id.as_str(), "openai");
    assert_eq!(deserialized.model_id.as_str(), "gpt-4o");
    assert_eq!(deserialized.kind(), ModelKind::Chat);
}
