use super::*;

#[test]
fn known_openrouter_model() {
    let price = lookup("openrouter", "openai/gpt-4o").unwrap();
    assert!((price.input_per_1m - 2.5).abs() < f64::EPSILON);
    assert!((price.output_per_1m - 10.0).abs() < f64::EPSILON);
}

#[test]
fn known_minimax_model() {
    let price = lookup("minimax", "minimax-m2.1").unwrap();
    assert!((price.input_per_1m - 0.2).abs() < f64::EPSILON);
    assert!((price.output_per_1m - 0.2).abs() < f64::EPSILON);
}

#[test]
fn compute_cost_basic() {
    let price = Some(Price {
        input_per_1m: 1.0,
        output_per_1m: 2.0,
        ..Default::default()
    });
    // 1.0 * 1000 / 1e6 + 2.0 * 500 / 1e6 = 0.001 + 0.001 = 0.002
    let cost = compute_cost(price, 1000, 500);
    assert!((cost - 0.002).abs() < 1e-12);
}

#[test]
fn compute_cost_video_dispatch() {
    let price = Some(Price {
        input_per_1m: 2.0,
        output_per_1m: 4.0,
        cached_per_1m: None,
        kind: PriceKind::Video,
        audio_per_hour: None,
    });
    // 2.0 * 1000 / 1e6 + 4.0 * 500 / 1e6 = 0.002 + 0.002 = 0.004
    let cost = compute_cost(price, 1000, 500);
    assert!((cost - 0.004).abs() < 1e-12);
}

#[test]
fn compute_cost_with_zero_tokens() {
    let price = Some(Price {
        input_per_1m: 5.0,
        output_per_1m: 10.0,
        ..Default::default()
    });
    assert!(compute_cost(price, 0, 0).abs() < f64::EPSILON);
}

#[test]
fn compute_cost_unknown_pricing() {
    // None means "unknown" — treat as free, no panic.
    assert!(compute_cost(None, 1_000_000, 1_000_000).abs() < f64::EPSILON);
}

#[test]
fn pricing_lookup_is_deterministic() {
    let a = lookup("openrouter", "anthropic/claude-sonnet-4").unwrap();
    let b = lookup("openrouter", "anthropic/claude-sonnet-4").unwrap();
    assert!((a.input_per_1m - b.input_per_1m).abs() < f64::EPSILON);
    assert!((a.output_per_1m - b.output_per_1m).abs() < f64::EPSILON);
    // Cross-provider fallback: a model registered under "openrouter"
    // can be found via a different provider id.
    let cross = lookup("minimax", "anthropic/claude-sonnet-4").unwrap();
    assert!((cross.input_per_1m - a.input_per_1m).abs() < f64::EPSILON);
}

#[test]
fn pricing_lookup_cross_provider_matches_minimax_m3() {
    // MiniMax-M3 is registered under ("minimax", "MiniMax-M3").
    // A request from "tokenrouter" with model "MiniMax-M3" should
    // still find the price via the cross-provider fallback.
    let price = lookup("tokenrouter", "MiniMax-M3").unwrap();
    assert!((price.input_per_1m - 1.0).abs() < f64::EPSILON);
    assert!((price.output_per_1m - 1.0).abs() < f64::EPSILON);
}

#[test]
fn pricing_lookup_truly_unknown_returns_none() {
    // A model that doesn't exist in ANY provider's entry.
    assert!(lookup("openrouter", "no/such-model-xyz").is_none());
    assert!(lookup("unknown-provider", "whatever").is_none());
}

#[test]
fn default_pricing_kind_is_chat() {
    let price = Price {
        input_per_1m: 1.0,
        output_per_1m: 2.0,
        ..Default::default()
    };
    assert_eq!(price.kind, PriceKind::Chat);
}

#[test]
fn serde_default_pricing_kind_is_chat() {
    let json = r#"{"input_per_1m": 1.0, "output_per_1m": 2.0}"#;
    let price: Price = serde_json::from_str(json).unwrap();
    assert_eq!(price.kind, PriceKind::Chat);
}

#[test]
fn compute_cost_audio_dispatch() {
    // Audio bills by duration: `prompt_tokens` carries milliseconds and the
    // rate is USD per hour.
    let price = Some(Price {
        input_per_1m: 0.0,
        output_per_1m: 0.0,
        cached_per_1m: None,
        kind: PriceKind::Audio,
        audio_per_hour: Some(3.6),
    });
    // 60_000 ms = 1/60 h => 3.6 / 60 = 0.06
    let cost = compute_cost(price, 60_000, 0);
    assert!((cost - 0.06).abs() < 1e-12, "got {cost}");
}

#[test]
fn compute_cost_image_dispatch() {
    let price = Some(Price {
        input_per_1m: 10.0,
        output_per_1m: 0.0,
        cached_per_1m: None,
        kind: PriceKind::Image,
        audio_per_hour: None,
    });
    let cost = compute_cost(price, 4, 0);
    assert!((cost - 40.0 / 1_000_000.0).abs() < 1e-15);
}

#[test]
fn compute_cost_with_cache_discount() {
    let price = Some(Price {
        input_per_1m: 3.0,
        output_per_1m: 15.0,
        cached_per_1m: Some(1.5),
        kind: PriceKind::Chat,
        audio_per_hour: None,
    });
    // 1000 prompt tokens total, 800 cached, 200 uncached, 100 completion tokens
    // non_cached cost = 200 * 3.0 / 1M = 0.0006
    // cached cost = 800 * 1.5 / 1M = 0.0012
    // completion cost = 100 * 15.0 / 1M = 0.0015
    // total = 0.0033
    let cost = compute_cost_with_cache(price, 1000, 100, Some(800));
    let expected = (200.0 * 3.0 + 800.0 * 1.5 + 100.0 * 15.0) / 1_000_000.0;
    assert!((cost - expected).abs() < 1e-9);
}

#[test]
fn compute_cost_without_cached_rate_bills_cache_at_input() {
    // No cached rate means no discount: every prompt token bills at input.
    // A percentage is never inferred from the input rate.
    let price = Some(Price {
        input_per_1m: 3.0,
        output_per_1m: 15.0,
        cached_per_1m: None,
        kind: PriceKind::Chat,
        audio_per_hour: None,
    });
    let with_cache = compute_cost_with_cache(price, 1000, 100, Some(800));
    let without_cache = compute_cost_with_cache(price, 1000, 100, None);
    assert!((with_cache - without_cache).abs() < 1e-12);
    let expected = (1000.0 * 3.0 + 100.0 * 15.0) / 1_000_000.0;
    assert!((with_cache - expected).abs() < 1e-9);
}

#[test]
fn compute_cost_uses_cached_rate_as_its_own_dollar_rate() {
    // The cached rate is a dollar rate in its own right: it does not have
    // to be any fraction of the input rate.
    let price = Some(Price {
        input_per_1m: 0.15,
        output_per_1m: 0.6,
        cached_per_1m: Some(0.02),
        kind: PriceKind::Chat,
        audio_per_hour: None,
    });
    let cost = compute_cost_with_cache(price, 1_000_000, 0, Some(1_000_000));
    assert!((cost - 0.02).abs() < 1e-12, "got {cost}");
}

#[test]
fn compute_cost_chat_dispatch_ignores_completion_for_audio() {
    let price = Some(Price {
        input_per_1m: 0.0,
        output_per_1m: 999_999.0,
        cached_per_1m: None,
        kind: PriceKind::Audio,
        audio_per_hour: Some(0.36),
    });
    // 10_000 ms = 1/360 h => 0.36 / 360 = 0.001. Completion tokens are
    // irrelevant: audio is never billed per output token.
    let cost = compute_cost(price, 10_000, 1_000_000);
    assert!((cost - 0.001).abs() < 1e-12, "got {cost}");
}

#[test]
fn compute_cost_unknown_kind_falls_back_to_chat() {
    let price = Some(Price {
        input_per_1m: 1.0,
        output_per_1m: 2.0,
        cached_per_1m: None,
        kind: PriceKind::Other,
        audio_per_hour: None,
    });
    let cost = compute_cost(price, 1000, 500);
    assert!((cost - 0.002).abs() < 1e-12);
}

#[test]
fn audio_price_matches_by_model_ignoring_provider() {
    // Whisper-class models are billed per hour of audio. The rate must come
    // from the model alone: a reseller id or a `:free` suffix must not hide
    // the vendor's official list price.
    let direct = lookup_audio_price_per_hour("whisper-large-v3").unwrap();
    assert!((direct - 0.111).abs() < f64::EPSILON);
    assert_eq!(
        lookup_audio_price_per_hour("openai/whisper-large-v3"),
        Some(direct)
    );
    assert_eq!(
        lookup_audio_price_per_hour("whisper-large-v3:free"),
        Some(direct)
    );
    assert_eq!(
        lookup_audio_price_per_hour("Whisper-Large-V3"),
        Some(direct)
    );
}

#[test]
fn audio_price_builds_audio_kind() {
    let p = lookup_audio_price("whisper-large-v3-turbo").unwrap();
    assert_eq!(p.kind, PriceKind::Audio);
    assert_eq!(p.audio_per_hour, Some(0.04));
}

#[test]
fn audio_catalog_holds_only_official_model_prices() {
    // No provider-scoped entries: a Cloudflare/Workers-AI alias of the same
    // model must resolve to the model's official rate, not to that
    // provider's subsidised one. Otherwise the same audio costs a different
    // amount depending on which target happened to serve it.
    assert_eq!(
        lookup_audio_price_per_hour("@cf/openai/whisper-large-v3-turbo"),
        lookup_audio_price_per_hour("whisper-large-v3-turbo"),
    );
    assert_eq!(
        lookup_audio_price_per_hour("@cf/openai/whisper"),
        lookup_audio_price_per_hour("whisper"),
    );
    // Every key in the table is a bare model id.
    for key in AUDIO_PRICING_TABLE.keys() {
        assert!(
            !key.contains('/') && !key.contains('@'),
            "audio catalog key `{key}` is provider-scoped"
        );
    }
}

#[test]
fn audio_cost_uses_hourly_rate_not_tokens() {
    // 4 seconds of Groq turbo => 4/3600 h * $0.04
    let p = lookup_audio_price("whisper-large-v3-turbo");
    let cost = compute_cost(p, 4_000, 0);
    let expected = 4.0 / 3600.0 * 0.04;
    assert!((cost - expected).abs() < 1e-15, "got {cost}");
}

#[test]
fn audio_cost_scales_with_duration() {
    let p = lookup_audio_price("whisper-large-v3");
    let one_hour = compute_cost(p, 3_600_000, 0);
    assert!((one_hour - 0.111).abs() < 1e-12, "got {one_hour}");
    let half = compute_cost(p, 1_800_000, 0);
    assert!((half - 0.0555).abs() < 1e-12, "got {half}");
}

#[test]
fn audio_cost_ignores_completion_tokens() {
    let p = lookup_audio_price("whisper-large-v3");
    let a = compute_cost(p, 60_000, 0);
    let b = compute_cost(p, 60_000, 999_999);
    assert!((a - b).abs() < 1e-15);
}

#[test]
fn unknown_audio_model_has_no_price() {
    assert!(lookup_audio_price("no-such-stt-model").is_none());
}
