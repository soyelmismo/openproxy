use super::*;

/// Every embedding the catalog declares must actually be classified as an
/// embedding, or the router would send it down the chat path.
#[test]
fn every_curated_embedding_is_typed_as_an_embedding() {
    for (id, _) in OPENROUTER_EMBEDDING_MODELS {
        assert_eq!(
            openproxy_types::capabilities::infer_model_type(id),
            "embedding",
            "{id} must be typed as an embedding"
        );
    }
}

/// The modalities each curated row ends up with, which is the whole point of
/// the catalog: these models are absent from `/models`, so nothing else
/// would ever declare what they accept.
#[test]
fn curated_embeddings_carry_the_modalities_their_cards_state() {
    let expected: &[(&str, &[&str])] = &[
        (
            "google/gemini-embedding-2",
            &["text", "image", "audio", "video", "document"],
        ),
        ("nvidia/nemotron-3.5-embed-8b:free", &["text", "image"]),
        ("nvidia/nemotron-3.5-embed-1b:free", &["text", "image"]),
        ("nvidia/nemotron-3-embed-1b:free", &["text", "image"]),
        (
            "nvidia/llama-nemotron-embed-vl-1b-v2:free",
            &["text", "image"],
        ),
        ("google/gemini-embedding-001", &["text"]),
        ("openai/text-embedding-3-large", &["text"]),
        ("qwen/qwen3-embedding-8b", &["text"]),
        ("perplexity/pplx-embed-v1-4b", &["text"]),
        ("mistralai/mistral-embed-2312", &["text"]),
    ];

    for (id, modalities) in expected {
        let caps = openproxy_types::capabilities::infer_capabilities(id);
        let inferred = openproxy_types::capabilities::infer_input_modalities_for_model(id, &caps);
        assert_eq!(inferred.to_vec(), *modalities, "{id}");
    }
}

/// The catalog is appended to whatever the upstream returned, which is how
/// the rows reach the database.
#[test]
fn curated_embeddings_are_appended_to_the_discovered_list() {
    let mut models = Vec::new();
    append_curated_embeddings(&mut models);
    assert_eq!(models.len(), OPENROUTER_EMBEDDING_MODELS.len());

    let ids: Vec<&str> = models.iter().map(|m| m.model_id.as_str()).collect();
    for (id, _) in OPENROUTER_EMBEDDING_MODELS {
        assert!(ids.contains(id), "{id} missing from the appended catalog");
    }
    // Every row is typed and carries modalities, not left blank.
    for model in &models {
        assert_eq!(model.model_type.as_deref(), Some("embedding"));
        assert!(model.input_modalities.is_some());
    }
}

/// If OpenRouter ever starts listing its embeddings, the upstream row must
/// win instead of producing a duplicate.
#[test]
fn curated_embeddings_do_not_duplicate_what_upstream_already_listed() {
    let upstream = build_discovered_model_full(
        "nvidia/nemotron-3.5-embed-8b:free".to_string(),
        Some("from upstream".to_string()),
        TargetFormat::Openai,
        Some(32_768),
        None,
    );
    let mut models = vec![upstream];
    append_curated_embeddings(&mut models);

    let matching: Vec<&DiscoveredModel> = models
        .iter()
        .filter(|m| m.model_id.as_str() == "nvidia/nemotron-3.5-embed-8b:free")
        .collect();
    assert_eq!(matching.len(), 1, "the curated row must not be added twice");
    assert_eq!(
        matching[0].display_name.as_deref(),
        Some("from upstream"),
        "the upstream row must survive untouched"
    );
    assert_eq!(matching[0].context_length, Some(32_768));
}

#[test]
fn test_infer_model_type_openrouter() {
    assert_eq!(infer_model_type_openrouter("openai/gpt-4", None), "chat");

    let img_arch = OpenRouterArchitecture {
        input_modalities: vec![],
        output_modalities: vec!["image".to_string()],
    };
    assert_eq!(
        infer_model_type_openrouter("some-model", Some(&img_arch)),
        "image"
    );

    let audio_arch = OpenRouterArchitecture {
        input_modalities: vec![],
        output_modalities: vec!["audio".to_string()],
    };
    assert_eq!(
        infer_model_type_openrouter("some-model", Some(&audio_arch)),
        "audio"
    );

    let mixed_arch = OpenRouterArchitecture {
        input_modalities: vec![],
        output_modalities: vec!["text".to_string(), "image".to_string()],
    };
    assert_eq!(
        infer_model_type_openrouter("some-model", Some(&mixed_arch)),
        "chat"
    );

    let decision_arch = OpenRouterArchitecture {
        input_modalities: vec![],
        output_modalities: vec!["decision".to_string()],
    };
    assert_eq!(
        infer_model_type_openrouter("some-model", Some(&decision_arch)),
        "decision"
    );

    let video_arch = OpenRouterArchitecture {
        input_modalities: vec!["text".to_string(), "image".to_string()],
        output_modalities: vec!["video".to_string()],
    };
    assert_eq!(
        infer_model_type_openrouter("some-model", Some(&video_arch)),
        "video"
    );
}

#[test]
fn test_video_input_sets_video_capability() {
    let entry = OpenRouterModelEntry {
        id: Some("some-model".to_string()),
        name: None,
        canonical_slug: None,
        hugging_face_id: None,
        context_length: None,
        architecture: Some(OpenRouterArchitecture {
            input_modalities: vec!["text".to_string(), "video".to_string()],
            output_modalities: vec!["text".to_string()],
        }),
        top_provider: None,
        supported_parameters: None,
    };
    let caps = derive_capabilities(&entry);
    assert_eq!(caps.video, Some(true));
    // Video input still implies vision+attachment, as before.
    assert_eq!(caps.vision, Some(true));
    assert_eq!(caps.attachment, Some(true));
}
