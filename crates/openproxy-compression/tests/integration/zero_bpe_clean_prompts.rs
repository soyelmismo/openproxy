//! Regression contract ensuring `CompressionMode::Lite` takes the 0-BPE
//! fast-path on already-clean prompts (both string and multipart array) while
//! still mutating dirty prompts and reporting exact BPE counts.

use openproxy_compression::token_estimate::estimate_prompt_tokens;
use openproxy_compression::{CompressionMode, apply_compression};
use openproxy_types::OpenAIMessage;

#[test]
fn clean_string_and_multipart_prompts_skip_bpe_under_lite() -> Result<(), serde_json::Error> {
    let mut string_msgs: Vec<OpenAIMessage> = serde_json::from_value(serde_json::json!([
        {"role": "system", "content": "You are a concise assistant."},
        {"role": "user", "content": "Explain how SQLite partial indexes work in two sentences."},
        {"role": "assistant", "content": "Partial indexes only index rows matching a WHERE predicate."}
    ]))?;

    let stats_str = apply_compression(&mut string_msgs, CompressionMode::Lite);
    assert!(
        stats_str.techniques.is_empty(),
        "clean string prompt should apply no techniques, got {:?}",
        stats_str.techniques
    );
    assert_eq!(stats_str.original_tokens, 0);
    assert_eq!(stats_str.compressed_tokens, 0);
    assert_eq!(stats_str.original_chars, stats_str.compressed_chars);
    assert!(stats_str.original_chars > 0);

    let mut multipart_msgs: Vec<OpenAIMessage> = serde_json::from_value(serde_json::json!([
        {
            "role": "user",
            "content": [
                {"type": "text", "text": "Summarize the attached specification cleanly."},
                {"type": "text", "text": "Keep the output under three bullet points."}
            ]
        },
        {
            "role": "assistant",
            "content": [
                {"type": "text", "text": "Sure, here is the summary."}
            ]
        }
    ]))?;

    let stats_mp = apply_compression(&mut multipart_msgs, CompressionMode::Lite);
    assert!(
        stats_mp.techniques.is_empty(),
        "clean multipart prompt should apply no techniques, got {:?}",
        stats_mp.techniques
    );
    assert_eq!(stats_mp.original_tokens, 0);
    assert_eq!(stats_mp.compressed_tokens, 0);
    assert_eq!(stats_mp.original_chars, stats_mp.compressed_chars);
    assert!(stats_mp.original_chars > 0);

    Ok(())
}

#[test]
fn dirty_prompt_mutates_and_reports_exact_bpe_counts() -> Result<(), serde_json::Error> {
    let mut msgs: Vec<OpenAIMessage> = serde_json::from_value(serde_json::json!([
        {
            "role": "user",
            "content": [
                {"type": "text", "text": "Clean multipart context block that stays intact."}
            ]
        },
        {
            "role": "user",
            "content": "hello\u{200B} world   \n\n\n\nnext line   "
        }
    ]))?;

    let stats = apply_compression(&mut msgs, CompressionMode::Lite);
    assert!(
        !stats.techniques.is_empty(),
        "dirty prompt must report applied techniques"
    );
    assert!(stats.compressed_chars < stats.original_chars);
    assert!(stats.original_tokens > 0);
    assert_eq!(
        stats.compressed_tokens,
        estimate_prompt_tokens(&msgs, None) as usize
    );

    Ok(())
}
