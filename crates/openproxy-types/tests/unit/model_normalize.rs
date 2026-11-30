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
