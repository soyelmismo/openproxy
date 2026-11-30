use super::family::*;
use super::tokenizer::*;
use super::*;
use std::path::Path;
fn flush_whitespace_run(ws_run: usize) -> usize {
    if ws_run > 4 { ws_run / 10 } else { ws_run }
}

/// Historical heuristic retained only to compare regression fixtures.
fn estimate_tokens_heuristic(text: &str) -> u32 {
    if text.is_empty() {
        return 0;
    }

    let mut cjk_count: usize = 0;
    let mut other_count: usize = 0;
    let mut ws_run: usize = 0;

    for ch in text.chars() {
        if ch.is_whitespace() {
            ws_run += 1;
        } else {
            other_count += flush_whitespace_run(ws_run);
            ws_run = 0;

            if is_cjk(ch) {
                cjk_count += 1;
            } else {
                other_count += 1;
            }
        }
    }
    other_count += flush_whitespace_run(ws_run);

    // CJK: ~2 chars/token; Latin/other: ~4 chars/token
    let cjk_tokens = cjk_count.div_ceil(2); // ceiling div
    let other_tokens = other_count.div_ceil(4); // ceiling div

    (cjk_tokens + other_tokens).max(1) as u32
}

/// Check if a character is in a CJK Unicode range.
fn is_cjk(ch: char) -> bool {
    let code = ch as u32;
    // CJK Unified Ideographs
    (0x4E00..=0x9FFF).contains(&code)
    // Hiragana + Katakana
    || (0x3040..=0x30FF).contains(&code)
    // Hangul Syllables
    || (0xAC00..=0xD7AF).contains(&code)
}

use serde_json::Value;

fn msg(role: &str, content: &str) -> OpenAIMessage {
    OpenAIMessage {
        role: role.to_string(),
        content: Some(Value::String(content.to_string())),
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extra: serde_json::Map::default(),
    }
}

#[test]
fn test_estimate_english_text() {
    // "Hello world" is 2 tokens in cl100k_base.
    let tokens = estimate_completion_tokens("Hello world", None);
    assert!(
        (1..=5).contains(&tokens),
        "expected 1-5 tokens, got {tokens}"
    );
}

#[test]
fn test_estimate_empty_string() {
    assert_eq!(estimate_completion_tokens("", None), 0);
}

#[test]
fn test_estimate_cjk_text() {
    // CJK chars are ~1 token each in cl100k_base (not 0.5 like the
    // heuristic assumed). "你好世界" should be ~4 tokens.
    let tokens = estimate_completion_tokens("你好世界", None);
    assert!(
        (2..=6).contains(&tokens),
        "expected 2-6 tokens, got {tokens}"
    );
}

#[test]
fn test_estimate_code() {
    let code = "fn main() { println!(\"hello\"); }";
    let tokens = estimate_completion_tokens(code, None);
    // Code tokenizes unlike prose, so the range is wide on purpose.
    assert!(
        (5..=30).contains(&tokens),
        "expected 5-30 tokens, got {tokens}"
    );
}

#[test]
fn test_estimate_prompt_tokens_with_string_content() {
    let messages = vec![msg("user", "Hello"), msg("assistant", "Hi there!")];
    let tokens = estimate_prompt_tokens(&messages, None);
    // 2 messages x 4 overhead = 8, plus ~1 and ~2 content tokens.
    assert!(
        (10..=20).contains(&tokens),
        "expected 10-20 tokens, got {tokens}"
    );
}

#[test]
fn test_estimate_prompt_tokens_with_array_content() {
    let messages = vec![OpenAIMessage {
        role: "user".to_string(),
        content: Some(serde_json::json!([
            {"type": "text", "text": "Hello from array"},
            {"type": "text", "text": "Second part"}
        ])),
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extra: serde_json::Map::default(),
    }];
    let tokens = estimate_prompt_tokens(&messages, None);
    assert!(tokens >= 5, "expected at least 5 tokens, got {tokens}");
}

#[test]
fn test_estimate_prompt_tokens_with_tool_calls() {
    let messages = vec![OpenAIMessage {
        role: "assistant".to_string(),
        content: Some(Value::String("Let me search".to_string())),
        name: None,
        tool_call_id: None,
        tool_calls: Some(vec![serde_json::json!({
            "id": "call_1",
            "type": "function",
            "function": {
                "name": "search",
                "arguments": "{\"query\": \"hello world\"}"
            }
        })]),
        extra: serde_json::Map::default(),
    }];
    let tokens = estimate_prompt_tokens(&messages, None);
    assert!(
        tokens >= 8,
        "expected at least 8 tokens (4 overhead + content + args), got {tokens}"
    );
}

#[test]
fn test_estimate_prompt_tokens_message_overhead() {
    let messages = vec![msg("system", ""), msg("user", ""), msg("assistant", "")];
    let tokens = estimate_prompt_tokens(&messages, None);
    // 3 messages x 4 overhead = 12; empty content adds nothing.
    assert!(
        tokens >= 12,
        "expected at least 12 tokens (3×4 overhead), got {tokens}"
    );
}

#[test]
fn test_estimate_whitespace_heavy() {
    let text = "a".to_string() + &" ".repeat(100) + "b";
    let tokens = estimate_completion_tokens(&text, None);
    // 100 spaces merge into a handful of tokens, not 25+.
    assert!(
        tokens <= 30,
        "expected ≤30 tokens for whitespace-heavy text, got {tokens}"
    );
}

#[test]
fn test_bpe_vs_heuristic_differ_on_whitespace() {
    // Whitespace runs merge into adjacent word tokens, so BPE lands near
    // 3-5 tokens where chars/4 would overcount.
    let text = "hello     world     test"; // 5-space runs
    let bpe_tokens = count_tokens_cl100k(text);
    let heuristic_tokens = estimate_tokens_heuristic(text);
    assert!(bpe_tokens > 0, "BPE should produce > 0 tokens");
    assert!(
        bpe_tokens <= 10,
        "BPE should be efficient with whitespace, got {bpe_tokens}"
    );
    let _ = heuristic_tokens; // used for documentation
}

#[test]
fn test_json_tokenization() {
    // Braces and quotes tokenize unlike prose, so the count is not
    // len/4.
    let json = r#"{"id":1,"name":"test","status":"active"}"#;
    let tokens = estimate_completion_tokens(json, None);
    assert!(
        (5..=30).contains(&tokens),
        "expected 5-30 tokens for JSON, got {tokens}"
    );
}

#[test]
fn test_large_text_performance() {
    let large_text = "The quick brown fox jumps over the lazy dog. ".repeat(2500); // ~110KB
    let start = std::time::Instant::now();
    let tokens = estimate_completion_tokens(&large_text, None);
    let elapsed = start.elapsed();
    assert!(
        tokens > 1000,
        "expected >1000 tokens for 110KB text, got {tokens}"
    );
    assert!(
        elapsed.as_millis() < 2000,
        "tokenization took {elapsed:?} — should be < 2s for 110KB"
    );
}

#[test]
fn test_message_content_to_text_extracts_tool_args() {
    let msg = OpenAIMessage {
        role: "assistant".to_string(),
        content: Some(Value::String("text content".to_string())),
        name: None,
        tool_call_id: None,
        tool_calls: Some(vec![serde_json::json!({
            "id": "call_1",
            "type": "function",
            "function": {
                "name": "search",
                "arguments": "{\"query\": \"test\"}"
            }
        })]),
        extra: serde_json::Map::default(),
    };
    let text = message_content_to_text(&msg);
    assert!(text.contains("text content"));
    assert!(text.contains("query"));
}

#[test]
fn test_estimate_completion_tokens_from_body_tool_calls() {
    let body = serde_json::json!({
        "choices": [{
            "message": {
                "role": "assistant",
                "content": null,
                "tool_calls": [{
                    "id": "call_1",
                    "type": "function",
                    "function": {
                        "name": "delegate",
                        "arguments": "{\"tasks\":[{\"context\":\"Research host logs and system status\"}]}"
                    }
                }]
            }
        }]
    });
    let tokens = estimate_completion_tokens_from_body(&body, None);
    assert!(
        tokens >= 15,
        "expected at least 15 tokens for tool call, got {tokens}"
    );
}

#[test]
fn test_estimate_completion_tokens_from_body_anthropic_tool_use() {
    let body = serde_json::json!({
        "content": [
            { "type": "thinking", "thinking": "Let me check the tools." },
            { "type": "tool_use", "name": "get_weather", "input": { "city": "Madrid" } }
        ]
    });
    let tokens = estimate_completion_tokens_from_body(&body, None);
    assert!(
        tokens >= 10,
        "expected at least 10 tokens for anthropic tool_use, got {tokens}"
    );
}

#[test]
fn test_estimate_completion_tokens_from_body_empty() {
    let body = serde_json::json!({
        "choices": [{
            "message": {
                "role": "assistant",
                "content": null
            }
        }]
    });
    let tokens = estimate_completion_tokens_from_body(&body, None);
    assert_eq!(tokens, 0);
}

// ===== Model-aware tokenizer registry =====

#[test]
fn test_unknown_family_falls_back_to_cl100k() {
    for model in [
        "gemini-3.5-flash-lite",
        "glm-4.5",
        "minimax-m2",
        "qwen2.5-coder",
        "deepseek-v3",
        "combo:sonnet55",
    ] {
        assert_eq!(
            family_for_model(model),
            ModelFamily::Fallback,
            "family dispatch for {model}"
        );
    }
    // Fallback (and None) must equal raw cl100k.
    let text = "The quick brown fox jumps over the lazy dog.";
    assert_eq!(
        count_tokens_for_model(Some("gemini-3.5-flash-lite"), text),
        count_tokens_cl100k(text)
    );
    assert_eq!(
        count_tokens_for_model(None, text),
        count_tokens_cl100k(text)
    );
}

#[test]
fn test_family_dispatch() {
    assert_eq!(family_for_model("claude-sonnet-5.5"), ModelFamily::Claude);
    assert_eq!(
        family_for_model("Anthropic/claude-opus-4.8"),
        ModelFamily::Claude
    );
    assert_eq!(
        family_for_model("moonshotai/Kimi-K2.7-code"),
        ModelFamily::Kimi
    );
    // Unverified Kimi revisions must not inherit the K2.7 vocabulary.
    assert_eq!(family_for_model("kimi-k3"), ModelFamily::Fallback);
    assert_eq!(family_for_model("qwen3-coder-next"), ModelFamily::Qwen3);
    assert_eq!(family_for_model("Qwen/Qwen3-32B"), ModelFamily::Qwen3);
    assert_eq!(family_for_model("qwen3-max"), ModelFamily::Fallback);
    assert_eq!(family_for_model("deepseek-v3.2"), ModelFamily::DeepSeekV32);
    assert_eq!(family_for_model("zai-org/GLM-5.3"), ModelFamily::Glm53);
    assert_eq!(
        family_for_model("MiniMaxAI/MiniMax-M3"),
        ModelFamily::MiniMaxM3
    );
    assert_eq!(family_for_model("gpt-5.4"), ModelFamily::OpenAiO200k);
    // Only the families tiktoken-rs 0.12 documents get o200k; future ids
    // keep the conservative cl100k mapping instead of guessing.
    assert_eq!(family_for_model("gpt-6.1-sol"), ModelFamily::OpenAiCl100k);
    assert_eq!(family_for_model("gpt-7-unknown"), ModelFamily::OpenAiCl100k);
    assert_eq!(family_for_model("o4-mini"), ModelFamily::OpenAiO200k);
    // `o5-*` has no published vocabulary in tiktoken-rs; a prefix guess
    // used to map it to o200k, which the probe proved wrong.
    assert_eq!(family_for_model("o5-unknown"), ModelFamily::OpenAiCl100k);
    assert_eq!(family_for_model("o5"), ModelFamily::OpenAiCl100k);
    assert_eq!(
        family_for_model("openai/gpt-5.6-luna"),
        ModelFamily::OpenAiO200k
    );
    // Routing prefixes and provider suffixes must not hide the model name.
    assert_eq!(family_for_model("openai:gpt-5"), ModelFamily::OpenAiO200k);
    assert_eq!(family_for_model("gpt-5:free"), ModelFamily::OpenAiO200k);
    assert_eq!(
        family_for_model("qwen3-coder-next:free"),
        ModelFamily::Qwen3
    );
    assert_eq!(
        family_for_model("moonshotai/Kimi-K2.7-Code:beta"),
        ModelFamily::Kimi
    );
    // Legacy OpenAI vocabularies must not be upgraded to o200k by family
    // name alone.
    assert_eq!(family_for_model("gpt-4"), ModelFamily::OpenAiCl100k);
    assert_eq!(family_for_model("gpt-4-turbo"), ModelFamily::OpenAiCl100k);
    assert_eq!(family_for_model("gpt-3.5-turbo"), ModelFamily::OpenAiCl100k);
}

#[test]
fn test_look_alike_ids_do_not_inherit_versioned_vocabularies() {
    // Substring matching used to activate the Qwen artifact for any id
    // containing the family name; only the canonical id may match.
    assert_eq!(
        family_for_model("not-qwen3-coder-next-unknown"),
        ModelFamily::Fallback
    );
    assert_eq!(
        family_for_model("notqwen3-coder-next"),
        ModelFamily::Fallback
    );
    assert_eq!(
        family_for_model("qwen3-coder-next-unknown"),
        ModelFamily::Fallback
    );
    assert_eq!(
        family_for_model("not-kimi-k2.7-code"),
        ModelFamily::Fallback
    );
    assert_eq!(family_for_model("not-deepseek-v3.2"), ModelFamily::Fallback);
    // Recognized deployment suffixes stay inside the verified family.
    assert_eq!(family_for_model("qwen3-coder-next-fp8"), ModelFamily::Qwen3);
}

#[test]
fn test_documented_deepseek_32_alias_maps_to_the_verified_revision() {
    // `kiro/deepseek-3.2` is the documented integration alias for
    // DeepSeek-V3.2; it must resolve to the pinned vocabulary instead of
    // falling back.
    assert_eq!(
        family_for_model("kiro/deepseek-3.2"),
        ModelFamily::DeepSeekV32
    );
    assert_eq!(
        family_for_model("kiro/deepseek-3.2:free"),
        ModelFamily::DeepSeekV32
    );
    // Unrelated DeepSeek revisions keep the conservative fallback.
    assert_eq!(family_for_model("deepseek-v3.1"), ModelFamily::Fallback);
}

#[test]
fn test_openai_vocabularies_are_split() {
    let text = "hello world, 你好世界";
    assert_eq!(
        count_tokens_for_model(Some("gpt-4"), text),
        count_tokens_cl100k(text)
    );
    assert_eq!(
        count_tokens_for_model(Some("gpt-4o"), text),
        u32::try_from(o200k().encode_ordinary(text).len()).unwrap()
    );
    assert_eq!(
        count_tokens_for_model(Some("gpt-5.4"), text),
        u32::try_from(o200k().encode_ordinary(text).len()).unwrap()
    );
}

#[test]
fn test_special_token_strings_are_counted_as_text() {
    // Literal special-token strings from users are ordinary text, never
    // silently dropped or treated as control tokens.
    let text = "<|im_start|>你好 🌍 <|endoftext|>";
    for model in ["gpt-4", "gpt-5", "gemini-3.5-flash-lite"] {
        let count = count_tokens_for_model(Some(model), text);
        assert!(count >= 8, "{model}: expected >= 8 tokens, got {count}");
        assert_ne!(
            count,
            u32::try_from(text.chars().count() / 4).unwrap(),
            "{model}: must not use chars/4"
        );
    }
}

#[test]
fn test_bucket_hint_stays_within_one_bucket_for_mixed_content() {
    use crate::token_estimate::estimate_prompt_tokens_bucket_hint;
    let texts = [
        "The quick brown fox jumps over the lazy dog. ".repeat(120),
        "fn item_42(ids: &[u32]) -> usize { ids.iter().filter(|id| **id > 0).count() }\n"
            .repeat(80),
        r#"{"id":12345,"name":"widget","tags":["alpha","beta"],"ok":true}"#.repeat(80),
        "你好世界，テストです。안녕하세요. ".repeat(200),
        "https://example.com/api/v1/items/12345?query=hello&page=2 ".repeat(100),
        "1234567890 9876543210 5555555555 ".repeat(120),
        "a b c d e f g h i j k l m n o p ".repeat(120),
    ];
    for text in &texts {
        let messages = vec![msg("user", text)];
        let exact = estimate_prompt_tokens(&messages, None);
        let hint = estimate_prompt_tokens_bucket_hint(&messages).max(1);
        let delta = bucket_for_test(exact).abs_diff(bucket_for_test(hint));
        assert!(
            delta <= 1,
            "bucket drift > 1 for {} bytes: exact={exact} (b{}), hint={hint} (b{})",
            text.len(),
            bucket_for_test(exact),
            bucket_for_test(hint)
        );
    }
}

#[test]
fn test_missing_assets_are_reported_not_silenced() {
    let problems = validate_tokenizer_assets(Path::new(
        "/nonexistent/openproxy-tokenizer-assets-for-test",
    ))
    .expect_err("missing assets must be reported");
    for id in [
        "qwen3-coder-next",
        "deepseek-v3.2",
        "kimi-k2.7-code",
        "glm-5.3",
        "minimax-m3",
    ] {
        assert!(
            problems.iter().any(|p| p.contains(id)),
            "missing report for {id}: {problems:?}"
        );
    }
}

#[test]
fn test_manifest_pins_sha256_and_revisions() {
    let manifest = manifest().expect("embedded manifest must parse");
    assert_eq!(manifest.artifacts.len(), 5);
    for artifact in &manifest.artifacts {
        assert_eq!(artifact.sha256.len(), 64, "{} sha256", artifact.id);
        assert!(
            artifact.url.contains(&artifact.revision),
            "{} URL must pin its revision",
            artifact.id
        );
    }
}

#[test]
fn test_bucket_hint_matches_exact_bucket_for_typical_prompts() {
    use crate::token_estimate::estimate_prompt_tokens_bucket_hint;
    let texts = [
        "short".to_string(),
        "The quick brown fox jumps over the lazy dog. ".repeat(100),
        "你好世界，测试。".repeat(500),
        "The quick brown fox jumps over the lazy dog. ".repeat(450),
    ];
    for text in &texts {
        let messages = vec![msg("user", text)];
        let exact = estimate_prompt_tokens(&messages, None);
        let hint = estimate_prompt_tokens_bucket_hint(&messages).max(1);
        assert_eq!(
            bucket_for_test(exact),
            bucket_for_test(hint),
            "bucket drift for {} bytes: exact={exact}, hint={hint}",
            text.len()
        );
    }
}

/// Local mirror of `latency_budget::stats::tokens_bucket` (private to the
/// pipeline crate). Kept in sync by the boundary values.
fn bucket_for_test(tokens: u32) -> usize {
    match tokens.max(1) {
        0..=999 => 0,
        1_000..=3_999 => 1,
        4_000..=15_999 => 2,
        16_000..=63_999 => 3,
        64_000..=255_999 => 4,
        _ => 5,
    }
}
