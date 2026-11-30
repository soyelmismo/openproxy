//! Compression pipeline: Lite + RTK modes.
//!
//! # Modes
//! - `Off`: No compression, zero overhead.
//! - `Lite`: 5 deterministic text-normalization techniques + content-shape
//!   routing (SmartCrusher for JSON arrays, LogCompressor for build logs,
//!   DiffCompressor for git diffs). Text is semantically unchanged, JSON
//!   lossless-first, logs and diffs lossy-but-recoverable.
//! - `Rtk`: Command-aware filtering for CLI tool output (git, test, build, etc.).
//! - `LiteRtk`: Both Lite and Rtk, in that order.

use crate::{content_router, lite, rtk, stats};
use stats::CompressionStats;

pub use openproxy_types::CompressionMode;
use openproxy_types::OpenAIMessage;

/// Trait for applying compression to a collection of messages.
pub trait TextCompressor {
    /// Compresses `messages` in-place and returns the list of technique identifiers applied.
    fn compress(&self, messages: &mut Vec<OpenAIMessage>) -> Vec<String>;
}

pub struct LiteCompressor;
impl TextCompressor for LiteCompressor {
    fn compress(&self, messages: &mut Vec<OpenAIMessage>) -> Vec<String> {
        lite::apply_lite(messages)
            .into_iter()
            .map(std::string::ToString::to_string)
            .collect()
    }
}

fn apply_content_routing_and_rtk(messages: &mut [OpenAIMessage], techniques: &mut Vec<String>) {
    let mut routed = vec![false; messages.len()];
    for (idx, msg) in messages.iter_mut().enumerate() {
        let applied = content_router::apply_content_routing(std::slice::from_mut(msg));
        if !applied.is_empty() {
            routed[idx] = true;
            techniques.extend(applied);
        }
    }
    techniques.extend(rtk::apply_rtk_skipping(messages, &routed));
}

pub struct RtkCompressor;
impl TextCompressor for RtkCompressor {
    fn compress(&self, messages: &mut Vec<OpenAIMessage>) -> Vec<String> {
        let mut techniques = Vec::new();
        apply_content_routing_and_rtk(messages, &mut techniques);
        techniques
    }
}

pub struct LiteRtkCompressor;
impl TextCompressor for LiteRtkCompressor {
    fn compress(&self, messages: &mut Vec<OpenAIMessage>) -> Vec<String> {
        let mut techniques = lite::apply_lite(messages)
            .into_iter()
            .map(std::string::ToString::to_string)
            .collect::<Vec<_>>();
        apply_content_routing_and_rtk(messages, &mut techniques);
        techniques
    }
}

impl TextCompressor for CompressionMode {
    fn compress(&self, messages: &mut Vec<OpenAIMessage>) -> Vec<String> {
        if *self == CompressionMode::Off {
            return Vec::new();
        }
        let compressor: &dyn TextCompressor = match self {
            CompressionMode::Lite => &LiteCompressor,
            CompressionMode::Rtk => &RtkCompressor,
            _ => &LiteRtkCompressor,
        };
        compressor.compress(messages)
    }
}

#[inline]
fn string_content_identity(msg: &OpenAIMessage) -> Option<(usize, usize)> {
    match &msg.content {
        Some(serde_json::Value::String(s)) => Some((s.as_ptr() as usize, s.len())),
        _ => None,
    }
}

/// Char and token counts before and after a `TextCompressor`, as unified
/// `CompressionStats`. Reuses pre-compression BPE token counts for messages
/// whose string buffer pointer and length were untouched by the compressor.
pub fn measure_compression<C: TextCompressor>(
    messages: &mut Vec<OpenAIMessage>,
    compressor: &C,
) -> CompressionStats {
    let mut pre_snapshots: std::collections::HashMap<(usize, usize), (usize, usize)> =
        std::collections::HashMap::with_capacity(messages.len());
    let mut original_chars = 0usize;
    let mut original_tokens = 0usize;

    for msg in messages.iter() {
        let id = string_content_identity(msg);
        let chars = msg.extract_text_cow().len();
        let tokens = crate::token_estimate::estimate_single_message_tokens(msg, None) as usize;
        original_chars += chars;
        original_tokens += tokens;
        if let Some(id) = id {
            pre_snapshots.entry(id).or_insert((chars, tokens));
        }
    }

    let techniques = compressor.compress(messages);
    if techniques.is_empty() {
        return CompressionStats::new(
            original_chars,
            original_chars,
            original_tokens,
            original_tokens,
            techniques,
        );
    }

    let mut compressed_chars = 0usize;
    let mut compressed_tokens = 0usize;
    for msg in messages.iter() {
        if let Some(id) = string_content_identity(msg)
            && let Some(&(chars, tokens)) = pre_snapshots.get(&id)
        {
            compressed_chars += chars;
            compressed_tokens += tokens;
        } else {
            compressed_chars += msg.extract_text_cow().len();
            compressed_tokens +=
                crate::token_estimate::estimate_single_message_tokens(msg, None) as usize;
        }
    }

    CompressionStats::new(
        original_chars,
        compressed_chars,
        original_tokens,
        compressed_tokens,
        techniques,
    )
}

/// Indica si el modo comprimido superaría el umbral de chars, sin clonar los
/// mensajes.
pub fn would_compress(messages: &[OpenAIMessage], mode: CompressionMode) -> bool {
    match mode {
        CompressionMode::Off => false,
        CompressionMode::Lite | CompressionMode::Rtk | CompressionMode::LiteRtk => {
            let chars = count_content_chars(messages);
            chars > 1000
        }
    }
}

pub fn apply_compression(
    messages: &mut Vec<OpenAIMessage>,
    mode: CompressionMode,
) -> CompressionStats {
    if mode == CompressionMode::Off {
        return CompressionStats::empty();
    }
    measure_compression(messages, &mode)
}

/// Chars totales del contenido textual de los mensajes.
fn count_content_chars(msgs: &[OpenAIMessage]) -> usize {
    msgs.iter().map(|m| m.extract_text_cow().len()).sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use openproxy_types::OpenAIMessage;
    use serde_json::Value;
    use std::fmt::Write;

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
    fn test_lite_rtk_applies_both() {
        // Message 1: triple+ newline triggers lite::collapse_whitespace.
        // Message 2: "git status" output triggers the rtk git-status filter.
        let mut messages = vec![
            msg("user", "hello\n\n\n\nworld"),
            msg(
                "user",
                "$ git status\nOn branch main\n  (use \"git add\" to update)\n\tmodified: foo.rs\nnothing added to commit\n",
            ),
        ];
        let stats = apply_compression(&mut messages, CompressionMode::LiteRtk);

        let techniques = stats.techniques;
        assert!(
            techniques.iter().any(|t| t.starts_with("lite::")),
            "expected at least one lite:: technique, got: {techniques:?}"
        );
        // rtk rules are formatted as "{filter_id}::{rule}" where filter_id is
        // e.g. "git-status" or "generic". Distinguish them from lite rules
        // by requiring a non-lite prefix.
        assert!(
            techniques.iter().any(|t| !t.starts_with("lite::")),
            "expected at least one non-lite (rtk-derived) technique, got: {techniques:?}"
        );
        assert!(stats.compressed_chars <= stats.original_chars);
    }

    #[test]
    fn test_lite_is_strictly_lossless() {
        let long_code = "fn important() {\n    println!(\"hello\");\n}\n".repeat(200);
        let mut messages = vec![
            msg("system", "sys prompt"),
            msg("system", "sys prompt"),
            msg("user", "line1\n\n\n\nline2"),
            OpenAIMessage {
                role: "tool".into(),
                content: Some(Value::String(long_code.clone())),
                name: None,
                tool_call_id: Some("call_1".into()),
                tool_calls: None,
                extra: serde_json::Map::default(),
            },
        ];
        let stats = apply_compression(&mut messages, CompressionMode::Lite);
        // dedup_system applied
        assert_eq!(messages.len(), 3);
        // whitespace collapsed on user message
        assert_eq!(
            messages[1]
                .content
                .as_ref()
                .and_then(|c| c.as_str())
                .unwrap(),
            "line1\n\nline2"
        );
        // tool message must be 100% untouched
        let tool_result = messages[2]
            .content
            .as_ref()
            .and_then(|c| c.as_str())
            .unwrap();
        assert_eq!(tool_result, &long_code);
        assert!(!stats.techniques.iter().any(|t| t.contains("smart_crusher")
            || t.contains("diff_compressor")
            || t.contains("truncated")));
    }

    #[test]
    fn test_rtk_routes_json_array_to_smart_crusher() {
        // A tool result containing a JSON array of 20 homogeneous items
        // should trigger SmartCrusher via the content router in RTK mode.
        let mut array = Vec::new();
        for i in 0..20 {
            array.push(serde_json::json!({
                "id": i,
                "name": format!("item{}", i),
                "status": "active",
                "value": i * 10,
            }));
        }
        let json_content = serde_json::to_string(&array).unwrap();
        let original_len = json_content.len();
        let mut messages = vec![OpenAIMessage {
            role: "tool".into(),
            content: Some(Value::String(json_content)),
            name: None,
            tool_call_id: Some("call_1".into()),
            tool_calls: None,
            extra: serde_json::Map::default(),
        }];
        let stats = apply_compression(&mut messages, CompressionMode::Rtk);
        assert!(
            stats
                .techniques
                .iter()
                .any(|t| t == "lite::smart_crusher_lossless"),
            "expected smart_crusher_lossless technique, got: {:?}",
            stats.techniques
        );
        let compressed = messages[0]
            .content
            .as_ref()
            .and_then(|c| c.as_str())
            .unwrap();
        assert!(
            compressed.len() < original_len,
            "compressed ({}) should be smaller than original ({})",
            compressed.len(),
            original_len
        );
        // CSV schema marker should be present
        assert!(
            compressed.contains("#schema:"),
            "expected CSV schema header"
        );
    }

    #[test]
    fn test_rtk_routes_git_diff_to_diff_compressor() {
        // A tool result containing a 40-line git diff should trigger
        // DiffCompressor via the content router in RTK mode.
        let mut diff = String::from("diff --git a/foo.rs b/foo.rs\n");
        diff.push_str("index abc..def 100644\n");
        diff.push_str("--- a/foo.rs\n");
        diff.push_str("+++ b/foo.rs\n");
        diff.push_str("@@ -1,40 +1,40 @@\n");
        for i in 0..40 {
            let _ = writeln!(diff, " context line {i}");
        }
        // Add some actual changes
        diff.push_str("+new line 1\n");
        diff.push_str("+new line 2\n");
        diff.push_str("-old line 1\n");
        let original_len = diff.len();
        let mut messages = vec![OpenAIMessage {
            role: "tool".into(),
            content: Some(Value::String(diff)),
            name: None,
            tool_call_id: Some("call_1".into()),
            tool_calls: None,
            extra: serde_json::Map::default(),
        }];
        let stats = apply_compression(&mut messages, CompressionMode::Rtk);
        assert!(
            stats
                .techniques
                .iter()
                .any(|t| t == "lite::diff_compressor"),
            "expected diff_compressor technique, got: {:?}",
            stats.techniques
        );
        let compressed = messages[0]
            .content
            .as_ref()
            .and_then(|c| c.as_str())
            .unwrap();
        assert!(
            compressed.len() < original_len,
            "compressed ({}) should be smaller than original ({})",
            compressed.len(),
            original_len
        );
    }

    #[test]
    fn test_rtk_routes_build_log_to_log_compressor() {
        // A tool result containing a 60-line pytest output should trigger
        // LogCompressor via the content router in RTK mode. We need ≥2 build-output
        // patterns: pytest banner + ≥5 lines with error/fail keywords.
        let mut log = String::from("===== test session starts =====\n");
        for i in 0..50 {
            let _ = writeln!(log, "test_module_{i} PASSED");
        }
        // 5 FAILED lines satisfy the "generic ≥5 error-token lines" pattern
        log.push_str("test_critical FAILED\n");
        log.push_str("test_other FAILED\n");
        log.push_str("test_another FAILED\n");
        log.push_str("test_yet_another FAILED\n");
        log.push_str("test_last FAILED\n");
        log.push_str("test_result: 50 passed, 5 failed\n");
        let original_len = log.len();
        let mut messages = vec![OpenAIMessage {
            role: "tool".into(),
            content: Some(Value::String(log)),
            name: None,
            tool_call_id: Some("call_1".into()),
            tool_calls: None,
            extra: serde_json::Map::default(),
        }];
        let stats = apply_compression(&mut messages, CompressionMode::Rtk);
        assert!(
            stats.techniques.iter().any(|t| t == "lite::log_compressor"),
            "expected log_compressor technique, got: {:?}",
            stats.techniques
        );
        let compressed = messages[0]
            .content
            .as_ref()
            .and_then(|c| c.as_str())
            .unwrap();
        assert!(
            compressed.len() < original_len,
            "compressed ({}) should be smaller than original ({})",
            compressed.len(),
            original_len
        );
    }

    #[test]
    fn test_rtk_skips_small_content() {
        // Content under 500 bytes should not be routed (not worth the
        // detection overhead).
        let mut messages = vec![msg("tool", "{\"a\":1}")];
        let stats = apply_compression(&mut messages, CompressionMode::Rtk);
        assert!(
            !stats.techniques.iter().any(|t| t.contains("smart_crusher")
                || t.contains("log_compressor")
                || t.contains("diff_compressor")),
            "small content should not trigger content routing, got: {:?}",
            stats.techniques
        );
    }

    #[test]
    fn test_rtk_does_not_route_user_messages() {
        // User messages are the operator's intent and never get compressed.
        let mut array = Vec::new();
        for i in 0..20 {
            array.push(serde_json::json!({"id": i, "name": format!("item{}", i)}));
        }
        let json_content = serde_json::to_string(&array).unwrap();
        let mut messages = vec![msg("user", &json_content)];
        let stats = apply_compression(&mut messages, CompressionMode::Rtk);
        assert!(
            !stats.techniques.iter().any(|t| t.contains("smart_crusher")),
            "user messages should not be routed to smart_crusher, got: {:?}",
            stats.techniques
        );
    }

    #[test]
    fn test_measure_compression_many_messages_reuses_snapshots() {
        let mut messages = Vec::with_capacity(501);
        for i in 0..500 {
            messages.push(msg("user", &format!("distinct message number {i}")));
        }
        messages.push(msg("user", "trailing\n\n\n\nnewlines"));
        let stats = apply_compression(&mut messages, CompressionMode::Lite);
        assert!(
            stats
                .techniques
                .iter()
                .any(|t| t == "lite::collapse_whitespace")
        );
        assert!(stats.compressed_chars < stats.original_chars);
        assert!(stats.compressed_tokens <= stats.original_tokens);
    }

    #[test]
    fn test_would_compress() {
        let small_msg = vec![msg("user", "hello world")];
        let large_msg = vec![msg("user", &"a".repeat(1001))];

        assert!(!would_compress(&small_msg, CompressionMode::Off));
        assert!(!would_compress(&large_msg, CompressionMode::Off));

        assert!(!would_compress(&small_msg, CompressionMode::Lite));
        assert!(would_compress(&large_msg, CompressionMode::Lite));

        assert!(!would_compress(&small_msg, CompressionMode::Rtk));
        assert!(would_compress(&large_msg, CompressionMode::Rtk));

        assert!(!would_compress(&small_msg, CompressionMode::LiteRtk));
        assert!(would_compress(&large_msg, CompressionMode::LiteRtk));
    }

    #[test]
    fn test_rtk_does_not_reprocess_smart_crusher_large_schema() {
        let mut array = Vec::new();
        for i in 0..150 {
            let status = if i == 42 { "error: boom" } else { "ok" };
            array.push(serde_json::json!({
                "id": i,
                "name": format!("item_{i}"),
                "status": status,
            }));
        }
        let json_content = serde_json::to_string(&array).unwrap();
        let mut messages = vec![OpenAIMessage {
            role: "tool".into(),
            content: Some(Value::String(json_content)),
            name: None,
            tool_call_id: Some("call_1".into()),
            tool_calls: None,
            extra: serde_json::Map::default(),
        }];

        let stats = apply_compression(&mut messages, CompressionMode::LiteRtk);
        assert!(
            stats
                .techniques
                .iter()
                .any(|t| t == "lite::smart_crusher_lossless"),
            "expected smart_crusher_lossless, got: {:?}",
            stats.techniques
        );
        assert!(
            !stats
                .techniques
                .iter()
                .any(|t| t.starts_with("generic::") || t.starts_with("generic-error::")),
            "rtk should not reprocess smart_crusher output, got: {:?}",
            stats.techniques
        );
        let compressed = messages[0]
            .content
            .as_ref()
            .and_then(|c| c.as_str())
            .unwrap();
        assert!(compressed.starts_with("#schema:id,name,status\n"));
        assert_eq!(compressed.lines().count(), 151);
        assert!(!compressed.contains("[rtk:truncated"));
    }
}
