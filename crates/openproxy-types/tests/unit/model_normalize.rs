use super::*;

#[test]
fn strips_provider_prefix() {
    assert_eq!(normalize_model_id("openai/gpt-4o"), "gpt-4o");
    assert_eq!(
        normalize_model_id("anthropic/claude-3-5-sonnet"),
        "claude-3-5-sonnet"
    );
    assert_eq!(
        normalize_model_id("meta-llama/llama-3.3-70b-instruct"),
        "llama-3.3-70b-instruct"
    );
}

#[test]
fn strips_multi_segment_prefix() {
    assert_eq!(
        normalize_model_id("cloudflare-workers-ai/@cf/meta/llama-3.1-8b-instruct"),
        "llama-3.1-8b-instruct"
    );
}

#[test]
fn strips_free_suffixes() {
    assert_eq!(normalize_model_id("openai/gpt-4o:free"), "gpt-4o");
    assert_eq!(normalize_model_id("openai/gpt-4o-free"), "gpt-4o");
    assert_eq!(normalize_model_id("openai/gpt-4o-free-trial"), "gpt-4o");
}

#[test]
fn test_normalize_model_id_cases() {
    const CASES: &[(&str, &str)] = &[
        ("anthropic/claude-3-5-sonnet-20241022", "claude-3-5-sonnet"),
        ("openai/gpt-4-turbo-2024-04-09", "gpt-4-turbo"),
        ("claude-sonnet-4-20250514", "claude-sonnet-4"),
        ("claude-3-7-sonnet-20250219", "claude-3-7-sonnet"),
        ("mistral/mistral-large-2407", "mistral-large"),
        ("deepseek/deepseek-chat-v1", "deepseek-chat"),
        ("deepseek/deepseek-chat-v2", "deepseek-chat"),
        ("google/gemini-2_5-pro", "gemini-2.5-pro"),
        ("gemini-1_5-flash", "gemini-1.5-flash"),
        (
            "anthropic/claude-3-5-sonnet-20241022:free",
            "claude-3-5-sonnet",
        ),
        ("openai/gpt-4o-2024-08-06-free", "gpt-4o"),
        ("gpt-4o", "gpt-4o"),
        ("claude-3-5-sonnet", "claude-3-5-sonnet"),
        (
            "meta-llama/llama-3.3-70b-instruct",
            "llama-3.3-70b-instruct",
        ),
        ("qwen/qwen2.5-72b-instruct", "qwen2.5-72b-instruct"),
        ("gpt-oss:120b", "gpt-oss-120b"),
        ("gpt-oss:120b:free", "gpt-oss-120b"),
        ("llama3:8b", "llama3-8b"),
    ];
    for &(input, expected) in CASES {
        assert_eq!(
            normalize_model_id(input),
            expected,
            "failed for input: {input}"
        );
    }
}

#[test]
fn strip_date_and_version_suffix_edge_cases() {
    // strip_date_suffix (-YYYY-MM-DD, len 11)
    assert_eq!(
        strip_date_suffix("gpt-4-turbo-2024-04-09"),
        Some("gpt-4-turbo")
    );
    assert_eq!(strip_date_suffix("model-2024-01-01"), Some("model"));
    assert_eq!(strip_date_suffix("short"), None);
    assert_eq!(strip_date_suffix("model-2024_04_09"), None);
    assert_eq!(strip_date_suffix("model-2024-04-9a"), None);
    assert_eq!(strip_date_suffix("model-2024-4-09"), None);

    // strip_4digit_suffix (-NNNN, len 5)
    assert_eq!(
        strip_4digit_suffix("mistral-large-2407"),
        Some("mistral-large")
    );
    assert_eq!(strip_4digit_suffix("model-1234"), Some("model"));
    assert_eq!(strip_4digit_suffix("model-123"), None);
    assert_eq!(strip_4digit_suffix("model-12345"), None);
    assert_eq!(strip_4digit_suffix("model_1234"), None);
    assert_eq!(strip_4digit_suffix("model-123a"), None);

    // strip_version_suffix (-vN)
    assert_eq!(
        strip_version_suffix("deepseek-chat-v1"),
        Some("deepseek-chat")
    );
    assert_eq!(strip_version_suffix("model-v25"), Some("model"));
    assert_eq!(strip_version_suffix("model-v"), None);
    assert_eq!(strip_version_suffix("model-va"), None);
    assert_eq!(strip_version_suffix("model_v1"), None);
}

#[test]
fn strip_compact_yyyymmdd_edge_cases() {
    // Valid compact form with 19xx or 20xx
    assert_eq!(
        strip_compact_yyyymmdd("claude-3-5-sonnet-20241022"),
        Some("claude-3-5-sonnet")
    );
    assert_eq!(strip_compact_yyyymmdd("model-19991231"), Some("model"));

    // Too short (len <= 9)
    assert_eq!(strip_compact_yyyymmdd("m-202410"), None);

    // Does not start with dash in the suffix
    assert_eq!(strip_compact_yyyymmdd("model_20241022"), None);
    assert_eq!(strip_compact_yyyymmdd("model20241022"), None);

    // Digits len != 8
    assert_eq!(strip_compact_yyyymmdd("model-2024102"), None);
    assert_eq!(strip_compact_yyyymmdd("model-202410223"), None);

    // Non-digit characters
    assert_eq!(strip_compact_yyyymmdd("model-2024102a"), None);

    // Invalid year (doesn't start with 19 or 20)
    assert_eq!(strip_compact_yyyymmdd("model-21241022"), None);
    assert_eq!(strip_compact_yyyymmdd("model-18991231"), None);
}

#[test]
fn handles_multibyte_utf8_safely() {
    assert_eq!(normalize_model_id("🤖-20241022"), "🤖");
    assert_eq!(normalize_model_id("modèle-2024-01-01"), "modèle");
    assert_eq!(normalize_model_id("🦀-v1"), "🦀");
}

#[test]
fn test_strip_fixed_suffix() {
    assert_eq!(
        strip_fixed_suffix("hello-world", 6, |s| s == "-world"),
        Some("hello")
    );
    assert_eq!(
        strip_fixed_suffix("hello-world", 6, |s| s == "-other"),
        None
    );
    assert_eq!(strip_fixed_suffix("short", 10, |_| true), None);
}

#[test]
fn test_candidate_normalized_forms() {
    let forms: Vec<&str> = candidate_normalized_forms("gpt-4o:free").collect();
    assert_eq!(forms, vec!["gpt-4o"]);

    let forms: Vec<&str> = candidate_normalized_forms("model-turbo:free").collect();
    assert_eq!(forms, vec!["model-turbo", "model"]);

    let forms: Vec<&str> =
        candidate_normalized_forms("claude-3-5-sonnet-preset-free-trial").collect();
    assert_eq!(forms, vec!["claude-3-5-sonnet-preset", "claude-3-5-sonnet"]);

    assert_eq!(candidate_normalized_forms("gpt-4o").count(), 0);
    assert_eq!(candidate_normalized_forms("").count(), 0);
    assert_eq!(candidate_normalized_forms(":free").count(), 0);
}

#[test]
fn test_candidate_normalized_forms_chained_suffixes() {
    let forms: Vec<&str> = candidate_normalized_forms("model-fast:thinking:online").collect();
    assert_eq!(forms, vec!["model-fast:thinking", "model-fast", "model"]);
}

#[test]
fn test_normalize_model_id_colons_and_suffixes() {
    assert_eq!(
        normalize_model_id("provider/custom-model:thinking:extended"),
        "custom-model-thinking"
    );
    assert_eq!(normalize_model_id("provider/model-v2:free"), "model");
}

#[test]
fn model_id_matches_target_accepts_vendor_prefixes_and_snapshots() {
    const MATCHES: &[(&str, &str)] = &[
        // Exact & vendor prefixes
        ("gpt-4o-mini", "gpt-4o-mini"),
        ("openai/gpt-4o-mini", "gpt-4o-mini"),
        ("gpt-4o-mini", "openai/gpt-4o-mini"),
        ("vendor/sub/gpt-4o-mini", "openai/gpt-4o-mini"),
        // -YYYY-MM-DD
        ("openai/gpt-4o-mini-2024-07-18", "gpt-4o-mini"),
        ("gpt-4o-2024-08-06", "gpt-4o-2024-11-20"),
        // -YYYYMMDD
        ("anthropic/claude-sonnet-4-20250514", "claude-sonnet-4"),
        ("claude-3-5-sonnet-20241022", "anthropic/claude-3-5-sonnet"),
        // -YYYYMM
        ("mistral/mistral-large-202505", "mistral-large"),
        // -MMDD
        ("mistral/mistral-large-2407", "mistral-large"),
        // -NNN (3-digit numeric revision)
        ("gemini-2.5-pro-002", "gemini-2.5-pro"),
        ("google/gemini-2.5-pro-001", "gemini-2.5-pro-002"),
        // -latest
        ("foo-latest", "foo"),
        ("google/gemini-pro-latest", "gemini-pro"),
        // Case-insensitivity & surrounding whitespace
        ("  OpenAI/GPT-4o-Mini-2024-07-18  ", "gpt-4o-mini"),
        ("ANTHROPIC/Claude-Sonnet-4-20250514", "  claude-sonnet-4 "),
        ("Foo-LATEST", "foo"),
    ];

    for &(reported, expected) in MATCHES {
        assert!(
            model_id_matches_target(reported, expected),
            "expected match for reported={reported:?} expected={expected:?}"
        );
    }
}

#[test]
fn model_id_matches_target_rejects_mismatches_and_false_prefixes() {
    const MISMATCHES: &[(&str, &str)] = &[
        ("gpt-4o-mini", "gpt-4o"),
        ("gpt-4o", "gpt-4o-mini"),
        ("org/open-model-large", "org/open-model"),
        ("org/open-model", "org/open-model-large"),
        ("claude-sonnet-4", "claude-opus-4"),
        // Non-ASCII-digit or non-snapshot suffixes are not stripped
        ("model-2024-07-1a", "model"),
        ("model-00a", "model"),
        ("model-12345", "model"),
        ("model-12", "model"),
        // Empty / whitespace / trailing-slash inputs
        ("", ""),
        ("   ", "   "),
        ("", "gpt-4o"),
        ("gpt-4o", ""),
        ("openai/", "openai/"),
        ("openai/", "gpt-4o"),
        ("gpt-4o", "openai/"),
    ];

    for &(reported, expected) in MISMATCHES {
        assert!(
            !model_id_matches_target(reported, expected),
            "expected mismatch for reported={reported:?} expected={expected:?}"
        );
    }
}

#[test]
fn model_id_matches_target_rejects_invalid_date_ranges_and_non_revision_numbers() {
    const REJECTED: &[(&str, &str)] = &[
        // Out-of-range dates (-YYYY-MM-DD, -YYYYMMDD, -YYYYMM)
        ("model-2024-99-99", "model"),
        ("model-2024-00-15", "model"),
        ("model-2024-13-01", "model"),
        ("model-2024-07-00", "model"),
        ("model-2024-07-32", "model"),
        ("model-1899-12-31", "model"),
        ("model-2100-01-01", "model"),
        ("model-20249999", "model"),
        ("model-18991231", "model"),
        ("model-202413", "model"),
        ("model-202400", "model"),
        // Invalid 4-digit suffixes (context/size numbers or zeros must not be stripped)
        ("model-0000", "model"),
        ("model-9999", "model"),
        ("model-4096", "model-8192"),
        ("model-4096", "model"),
        ("model-8192", "model"),
        // Invalid 3-digit suffixes (must be 001..=099; 000/256/512 must not be stripped)
        ("model-000", "model"),
        ("model-256", "model-512"),
        ("model-256", "model"),
        ("model-512", "model"),
        ("model-100", "model"),
    ];

    for &(reported, expected) in REJECTED {
        assert!(
            !model_id_matches_target(reported, expected),
            "expected mismatch for reported={reported:?} expected={expected:?}"
        );
    }
}

#[test]
fn model_id_matches_target_rejects_combo_aliases() {
    const COMBO_CASES: &[(&str, &str)] = &[
        ("combo:foo", "combo:foo"),
        ("COMBO:foo", "combo:foo"),
        ("  combo:foo  ", "combo:foo"),
        ("openai/combo:foo", "combo:foo"),
        ("openai/combo:foo", "openai/combo:foo"),
        ("openai/COMBO:bar", "bar"),
        ("combo:foo", "foo"),
        ("foo", "combo:foo"),
    ];

    for &(reported, expected) in COMBO_CASES {
        assert!(
            !model_id_matches_target(reported, expected),
            "combo alias must never match: reported={reported:?} expected={expected:?}"
        );
    }
}
