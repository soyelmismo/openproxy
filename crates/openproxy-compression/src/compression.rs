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
#[path = "../tests/unit/compression.rs"]
mod tests;
