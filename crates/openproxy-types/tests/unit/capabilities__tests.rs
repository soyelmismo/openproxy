use super::*;

#[test]
fn infer_vision_for_gpt4o() {
    let caps = infer_capabilities("openai/gpt-4o");
    assert_eq!(caps.vision, Some(true));
}

#[test]
fn infer_no_vision_for_gpt35() {
    let caps = infer_capabilities("openai/gpt-3.5-turbo");
    assert_eq!(caps.vision, None);
}

#[test]
fn infer_reasoning_for_o1() {
    let caps = infer_capabilities("openai/o1-preview");
    assert_eq!(caps.reasoning, Some(true));
    assert_eq!(caps.thinking, Some(true));
}

#[test]
fn attachment_mirrors_vision() {
    let caps = infer_capabilities("anthropic/claude-3-5-sonnet");
    assert_eq!(caps.vision, Some(true));
    assert_eq!(caps.attachment, Some(true));
}

#[test]
fn tool_calling_default_true() {
    let caps = infer_capabilities("some/random-model");
    assert_eq!(caps.tool_calling, Some(true));
    assert_eq!(caps.structured_output, Some(true));
    assert_eq!(caps.temperature, Some(true));
}

#[test]
fn context_length_for_known_models() {
    assert_eq!(
        infer_context_length("anthropic/claude-sonnet-4"),
        Some(200_000)
    );
    assert_eq!(
        infer_context_length("google/gemini-2.5-pro"),
        Some(1_048_576)
    );
    assert_eq!(infer_context_length("openai/gpt-4o"), Some(128_000));
}

#[test]
fn model_type_classification() {
    assert_eq!(infer_model_type("text-embedding-3-small"), "embedding");
    assert_eq!(
        infer_model_type("openai/text-embedding-3-large"),
        "embedding"
    );
    assert_eq!(infer_model_type("baai/bge-large-en-v1.5"), "embedding");
    assert_eq!(infer_model_type("qwen3-embedding-8b"), "embedding");
    assert_eq!(infer_model_type("dall-e-3"), "image");
    assert_eq!(infer_model_type("black-forest-labs/flux-1.1"), "image");
    assert_eq!(infer_model_type("sdxl-lightning"), "image");
    assert_eq!(infer_model_type("gpt-4o"), "chat");
    assert_eq!(infer_model_type("whisper-1"), "audio");
    assert_eq!(infer_model_type("inworld-tts2"), "audio");
    assert_eq!(infer_model_type("melotts"), "audio");
    assert_eq!(infer_model_type("cohere/rerank-v3"), "rerank");
    assert_eq!(
        infer_model_type("accounts/fireworks/models/qwen3-reranker-8b"),
        "rerank"
    );
    assert_eq!(infer_model_type("typesafe/jev-latest"), "decision");
    assert_eq!(infer_model_type("convaiinnovations/laya"), "decision");
    assert_eq!(infer_model_type("systemone-router"), "decision");
}

#[test]
fn infer_decisions_capability() {
    let caps = infer_capabilities("typesafe/jev-latest");
    assert_eq!(caps.decisions, Some(true));
    let caps_laya = infer_capabilities("convaiinnovations/laya");
    assert_eq!(caps_laya.decisions, Some(true));
    let caps_chat = infer_capabilities("openai/gpt-4o");
    assert_eq!(caps_chat.decisions, None);
}

#[test]
fn false_positive_guards() {
    assert_eq!(
        infer_model_type("YoannDev90/diffusiongemma-26b-a4b-it:free"),
        "chat"
    );
    assert_eq!(infer_model_type("gemma-4-31b-sdft-heretic-rp"), "chat");
    assert_eq!(infer_model_type("gpt-4o-audio-preview"), "chat");
    assert_eq!(infer_model_type("gemini-2.0-flash-lite"), "chat");
    assert_eq!(
        infer_model_type("gemini-2.0-flash-lite-preview-02-05"),
        "chat"
    );
    assert_eq!(infer_model_type("gemini-1.5-flash-8b"), "chat");
    assert_eq!(infer_model_type("gemini-2.5-flash"), "chat");
    assert_eq!(
        infer_model_type("gemini-2.0-flash-thinking-exp-01-21"),
        "chat"
    );
    assert_eq!(infer_model_type("imagen-3.0-generate-002"), "image");
    assert_eq!(infer_model_type("google/imagen-3"), "image");
    assert_eq!(infer_model_type("deepgram-flux"), "audio");
    assert_eq!(infer_model_type("@cf/deepgram/flux"), "audio");
}

#[test]
fn modality_inference_consistency() {
    assert_eq!(
        infer_output_modalities("text-embedding-3-small"),
        vec!["embedding"]
    );
    assert_eq!(
        infer_output_modalities("black-forest-labs/flux-1.1"),
        vec!["image"]
    );
    assert_eq!(infer_output_modalities("whisper-1"), vec!["text"]);
    assert_eq!(
        infer_input_modalities_for_model("whisper-1", &ModelCapabilities::empty()),
        vec!["audio"]
    );
    assert_eq!(infer_output_modalities("tts-1"), vec!["audio"]);
    assert_eq!(
        infer_input_modalities_for_model("tts-1", &ModelCapabilities::empty()),
        vec!["text"]
    );
    assert_eq!(infer_output_modalities("gpt-4o"), vec!["text"]);
    assert_eq!(
        infer_output_modalities("gpt-4o-audio-preview"),
        vec!["text", "audio"]
    );
}

#[test]
fn family_inference() {
    assert_eq!(
        infer_family("openai/gpt-4o-mini"),
        Some("gpt-4o".to_string())
    );
    assert_eq!(
        infer_family("anthropic/claude-3-5-sonnet-20241022"),
        Some("claude-3-5".to_string())
    );
    assert_eq!(infer_family("unknown/some-model"), None);
}

#[test]
fn infer_max_output_tokens_known() {
    assert_eq!(
        infer_max_output_tokens("anthropic/claude-sonnet-4"),
        Some(8_192)
    );
    assert_eq!(
        infer_max_output_tokens("google/gemini-2.5-pro"),
        Some(65_536)
    );
    assert_eq!(infer_max_output_tokens("openai/gpt-4o"), Some(16_384));
    assert_eq!(
        infer_max_output_tokens("deepseek/deepseek-chat"),
        Some(32_768)
    );
}

#[test]
fn infer_max_output_tokens_unknown() {
    assert_eq!(infer_max_output_tokens("unknown/some-model"), None);
}

#[test]
fn test_find_substring_match() {
    const TABLE: &[(&str, u32)] = &[("alpha", 1), ("beta", 2), ("gamma", 3)];
    assert_eq!(find_substring_match("contains-beta-here", TABLE), Some(2));
    assert_eq!(find_substring_match("contains-alpha-here", TABLE), Some(1));
    assert_eq!(find_substring_match("contains-none", TABLE), None);
}

#[test]
fn test_resolve_effective_model_type() {
    const RESOLVE_CASES: &[(&str, bool, &str, &str)] = &[
        ("audio", false, "chat", "chat"),
        ("image", false, "chat", "image"),
        ("", false, "chat", "chat"),
        ("chat", false, "embedding", "embedding"),
        ("embedding", false, "rerank", "rerank"),
        ("chat", false, "image", "image"),
        ("chat", false, "audio", "audio"),
        ("audio", true, "chat", "audio"),
        ("audio", false, "audio", "audio"),
    ];
    for &(endpoint, has_audio, inferred, expected) in RESOLVE_CASES {
        assert_eq!(
            resolve_effective_model_type(endpoint, has_audio, inferred),
            expected,
            "resolve failed for ({endpoint}, {has_audio}, {inferred})"
        );
    }

    const INFER_CASES: &[(&str, &str)] = &[
        ("gemini-3.7-flash-low", "chat"),
        ("gemini-2.5-flash-preview-tts", "audio"),
        ("grok-4", "chat"),
        ("grok-stt", "audio"),
        ("grok-imagine-image", "image"),
        ("spacexai/grok-imagine-image-2.0", "image"),
        ("sdxl-aungir-t6ao45", "image"),
        ("sao10k/l3.3-euryale-70b", "chat"),
        ("qwen/qwen3-asr-flash", "audio"),
        ("gpt-4o-mini-tts:free", "audio"),
        ("seedream-v4", "image"),
        ("nano-banana-pro", "image"),
        ("lucid-origin", "image"),
        ("@cf/baai/bge-reranker-base", "rerank"),
    ];
    for &(model_id, expected) in INFER_CASES {
        assert_eq!(
            infer_model_type(model_id),
            expected,
            "infer failed for {model_id}"
        );
    }
}

#[test]
fn test_contains_delimited_token() {
    assert!(contains_delimited_token("o1", "o1"));
    assert!(contains_delimited_token("openai/o1", "o1"));
    assert!(contains_delimited_token("o1-preview", "o1"));
    assert!(contains_delimited_token("model_o1_v1", "o1"));
    assert!(contains_delimited_token("model.o1.v1", "o1"));
    assert!(contains_delimited_token("model:o1:v1", "o1"));
    assert!(contains_delimited_token("model o1 v1", "o1"));

    assert!(!contains_delimited_token("mono1", "o1"));
    assert!(!contains_delimited_token("o10", "o1"));
    assert!(!contains_delimited_token("solo123", "o1"));
}

#[test]
fn test_model_capabilities_flexible_deserialization() {
    let json_int =
        r#"{"vision":1,"tool_calling":1,"reasoning":1,"thinking":true,"temperature":true}"#;
    let caps = ModelCapabilities::from_json(Some(json_int));
    assert_eq!(caps.vision, Some(true));
    assert_eq!(caps.tool_calling, Some(true));
    assert_eq!(caps.reasoning, Some(true));
    assert_eq!(caps.thinking, Some(true));
    assert_eq!(caps.temperature, Some(true));

    let json_zero = r#"{"vision":0,"tool_calling":1,"reasoning":0}"#;
    let caps_zero = ModelCapabilities::from_json(Some(json_zero));
    assert_eq!(caps_zero.vision, Some(false));
    assert_eq!(caps_zero.tool_calling, Some(true));
    assert_eq!(caps_zero.reasoning, Some(false));
}
#[test]
fn test_model_capabilities_to_json_and_merge_union() {
    let empty_caps = ModelCapabilities::empty();
    assert_eq!(empty_caps.to_json(), None);

    let mut caps_a = ModelCapabilities {
        vision: Some(true),
        ..ModelCapabilities::empty()
    };
    let caps_b = ModelCapabilities {
        tool_calling: Some(true),
        reasoning: Some(true),
        ..ModelCapabilities::empty()
    };

    assert!(caps_a.to_json().is_some());
    caps_a.merge_union(&caps_b);

    assert_eq!(caps_a.vision, Some(true));
    assert_eq!(caps_a.tool_calling, Some(true));
    assert_eq!(caps_a.reasoning, Some(true));
}

#[test]
fn test_infer_modality_json_helpers() {
    let input_json = infer_input_modalities_json("openai/gpt-4o");
    assert!(input_json.contains("text"));
    assert!(input_json.contains("image"));

    let output_json = infer_output_modalities_json("dall-e-3");
    assert_eq!(output_json, r#"["image"]"#);
}

#[test]
fn test_is_stt_model() {
    assert!(is_stt_model("openai/whisper-1"));
    assert!(is_stt_model("qwen/qwen3-asr-flash"));
    assert!(is_stt_model("sensevoice-small"));
    assert!(is_stt_model("speechmatics-en"));
    assert!(is_stt_model("custom-stt-model"));
    assert!(is_stt_model("audio-transcription-v1"));

    assert!(!is_stt_model("openai/gpt-4o"));
    assert!(!is_stt_model("dall-e-3"));
    assert!(!is_stt_model("anthropic/claude-3-5-sonnet"));
}

#[test]
fn test_infer_default_output_modalities() {
    assert_eq!(infer_default_output_modalities(), vec!["text"]);
}

#[test]
fn video_model_type_and_modalities() {
    for id in [
        "openai/sora-2",
        "google/veo-3.1-generate-preview",
        "kling-2.5-turbo",
        "hunyuan-video-art",
        "stable-video-diffusion",
        "wan2.2-t2v",
    ] {
        assert_eq!(
            infer_model_type(id),
            "video",
            "{id} must be classified as video"
        );
        assert_eq!(infer_output_modalities(id), vec!["video"], "{id} output");
        assert_eq!(
            infer_input_modalities_json(id),
            r#"["text","image"]"#,
            "{id} input"
        );
    }
    // The video flag must surface in capabilities like every other flag.
    let caps = infer_capabilities("openai/sora-2");
    assert_eq!(caps.video, Some(true));
}

#[test]
fn video_input_flag_flows_into_chat_modalities() {
    // A chat model whose stored capabilities declare video must advertise the
    // video input modality when the catalog falls back to inference.
    let mut caps = ModelCapabilities::empty();
    caps.video = Some(true);
    assert_eq!(
        infer_input_modalities(&caps),
        vec!["text", "video"],
        "caps.video must push the video input modality"
    );
    let mods = infer_input_modalities_for_model("some-chat-model", &caps);
    assert_eq!(mods, vec!["text", "video"]);
}

#[test]
fn video_capability_serializes_and_merges() {
    let json = r#"{"video":1}"#;
    let caps = ModelCapabilities::from_json(Some(json));
    assert_eq!(caps.video, Some(true));
    assert!(!caps.is_empty());
    assert_eq!(caps.to_json().as_deref(), Some(r#"{"video":true}"#));

    let mut merged = ModelCapabilities::empty();
    merged.merge_union(&caps);
    assert_eq!(merged.video, Some(true));
    // Union never downgrades a positive flag from the other side.
    let mut has_video = ModelCapabilities {
        video: Some(true),
        ..ModelCapabilities::empty()
    };
    has_video.merge_union(&ModelCapabilities::empty());
    assert_eq!(has_video.video, Some(true));
}

#[test]
fn text_models_are_not_video() {
    for id in [
        "gpt-4o",
        "deepseek-chat",
        "qwen3-vl-8b",
        "dall-e-3",
        "whisper-1",
    ] {
        assert_ne!(
            infer_model_type(id),
            "video",
            "{id} must not be classified as video"
        );
        assert_eq!(infer_capabilities(id).video, None, "{id} caps.video");
    }
    // A chat guard family wins over a video-looking name, same as image/audio.
    assert_eq!(infer_model_type("gemini-2.5-flash"), "chat");
}

#[test]
fn embedding_input_modalities_parse_into_the_typed_vocabulary() {
    // Seam guard: the capability layer emits bare strings, the multimodal
    // embedding schema parses them into `EmbeddingModality`. If either side
    // drifts, this fails instead of a request silently losing a modality.
    use crate::EmbeddingModality;

    let multimodal = infer_input_modalities_for_model(
        "voyage-multimodal-3",
        &infer_capabilities("voyage-multimodal-3"),
    );
    assert!(multimodal.contains(&"image"), "{multimodal:?}");

    let text_only = infer_input_modalities_for_model(
        "text-embedding-3-small",
        &infer_capabilities("text-embedding-3-small"),
    );
    assert_eq!(text_only, vec!["text"]);

    for model in [
        "voyage-multimodal-3",
        "text-embedding-3-small",
        "jina-clip-v2",
        "gemini-embedding-2",
        "bge-m3",
    ] {
        for emitted in infer_input_modalities_for_model(model, &infer_capabilities(model)) {
            assert!(
                EmbeddingModality::parse(emitted).is_ok(),
                "capabilities emit {emitted:?} for {model}, which the embedding schema cannot parse"
            );
        }
    }
}

#[test]
fn infer_vision_for_gpt5_gpt6_and_claude5() {
    for id in [
        "gpt-6.3-astra",
        "codex/gpt-6.3-astra",
        "gpt-5.4",
        "claude-5-sonnet",
        "claude-sonnet-5-5",
        "claude-opus-4-5",
        "claude-fable-1",
    ] {
        let caps = infer_capabilities(id);
        assert_eq!(caps.vision, Some(true), "{id} should infer vision");
        assert_eq!(caps.attachment, Some(true), "{id} should infer attachment");
        let mods = infer_input_modalities_for_model(id, &caps);
        assert!(
            mods.contains(&"image"),
            "{id} should include image modality, got {mods:?}"
        );
    }
}
