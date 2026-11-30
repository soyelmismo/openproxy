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

use crate::token_estimate::{ModelFamily, estimate_single_message_tokens_with_text};
use crate::{content_router, lite, rtk, stats};
use stats::CompressionStats;

pub use openproxy_types::CompressionMode;
use openproxy_types::OpenAIMessage;

/// Trait for applying compression to a collection of messages.
pub trait TextCompressor {
    /// Compresses `messages` in-place and returns the list of technique identifiers applied.
    fn compress(&self, messages: &mut Vec<OpenAIMessage>) -> Vec<String>;

    /// Fast zero-allocation pre-check returning `false` when `compress` is
    /// guaranteed to be a no-op, allowing `measure_compression` to skip BPE.
    fn may_compress(&self, _messages: &[OpenAIMessage]) -> bool {
        true
    }
}

pub struct LiteCompressor;
impl TextCompressor for LiteCompressor {
    fn compress(&self, messages: &mut Vec<OpenAIMessage>) -> Vec<String> {
        lite::apply_lite(messages)
            .into_iter()
            .map(std::string::ToString::to_string)
            .collect()
    }

    fn may_compress(&self, messages: &[OpenAIMessage]) -> bool {
        lite::needs_any_lite_compression(messages)
    }
}

fn apply_content_routing_and_rtk(messages: &mut [OpenAIMessage], techniques: &mut Vec<String>) {
    let mut routed = vec![false; messages.len()];
    for (idx, msg) in messages.iter_mut().enumerate() {
        if let Some(tech) = content_router::route_single_message(msg) {
            routed[idx] = true;
            techniques.push(tech);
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

    fn may_compress(&self, messages: &[OpenAIMessage]) -> bool {
        match self {
            CompressionMode::Off => false,
            CompressionMode::Lite => lite::needs_any_lite_compression(messages),
            CompressionMode::Rtk | CompressionMode::LiteRtk => true,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ContentIdentity {
    String {
        ptr: usize,
        len: usize,
    },
    Array {
        ptr: usize,
        len: usize,
        parts_hash: u64,
    },
}

fn hash_array_parts(parts: &[serde_json::Value]) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};

    let mut hasher = DefaultHasher::new();
    for part in parts {
        match part {
            serde_json::Value::Object(obj) => {
                1u8.hash(&mut hasher);
                obj.len().hash(&mut hasher);
                if let Some(s) = obj.get("text").and_then(serde_json::Value::as_str) {
                    (s.as_ptr() as usize, s.len()).hash(&mut hasher);
                } else if let Some(s) = obj.get("content").and_then(serde_json::Value::as_str) {
                    (s.as_ptr() as usize, s.len()).hash(&mut hasher);
                }
            }
            serde_json::Value::String(s) => {
                2u8.hash(&mut hasher);
                (s.as_ptr() as usize, s.len()).hash(&mut hasher);
            }
            _ => 3u8.hash(&mut hasher),
        }
    }
    hasher.finish()
}

#[inline]
fn content_identity(msg: &OpenAIMessage) -> Option<ContentIdentity> {
    match &msg.content {
        Some(serde_json::Value::String(s)) => Some(ContentIdentity::String {
            ptr: s.as_ptr() as usize,
            len: s.len(),
        }),
        Some(serde_json::Value::Array(parts)) => Some(ContentIdentity::Array {
            ptr: parts.as_ptr() as usize,
            len: parts.len(),
            parts_hash: hash_array_parts(parts),
        }),
        _ => None,
    }
}

struct PreSnapshot {
    id: ContentIdentity,
    chars: usize,
    tokens: usize,
}

fn find_snapshot(
    pre_snapshots: &[Option<PreSnapshot>],
    id: ContentIdentity,
    cursor: &mut usize,
) -> Option<(usize, usize)> {
    if let Some(Some(snap)) = pre_snapshots.get(*cursor)
        && snap.id == id
    {
        *cursor += 1;
        return Some((snap.chars, snap.tokens));
    }
    if let Some((offset, snap)) = pre_snapshots
        .get(*cursor..)
        .into_iter()
        .flatten()
        .enumerate()
        .find_map(|(i, s)| s.as_ref().filter(|s| s.id == id).map(|s| (i, s)))
    {
        *cursor += offset + 1;
        return Some((snap.chars, snap.tokens));
    }
    pre_snapshots[..(*cursor).min(pre_snapshots.len())]
        .iter()
        .flatten()
        .find(|s| s.id == id)
        .map(|s| (s.chars, s.tokens))
}

/// Char and token counts before and after a `TextCompressor`, as unified
/// `CompressionStats`. Reuses pre-compression BPE token counts for messages
/// whose string buffer pointer and length were untouched by the compressor.
pub fn measure_compression<C: TextCompressor>(
    messages: &mut Vec<OpenAIMessage>,
    compressor: &C,
) -> CompressionStats {
    if !compressor.may_compress(messages) {
        let original_chars = count_content_chars(messages);
        return CompressionStats::new(original_chars, original_chars, 0, 0, Vec::new());
    }

    let mut pre_snapshots: Vec<Option<PreSnapshot>> = Vec::with_capacity(messages.len());
    let mut original_chars = 0usize;
    let mut original_tokens = 0usize;

    for msg in messages.iter() {
        let id = content_identity(msg);
        let cow = msg.extract_text_cow();
        let chars = cow.len();
        let tokens =
            estimate_single_message_tokens_with_text(msg, &cow, ModelFamily::Fallback) as usize;
        original_chars += chars;
        original_tokens += tokens;
        pre_snapshots.push(id.map(|id| PreSnapshot { id, chars, tokens }));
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
    let mut cursor = 0usize;
    for msg in messages.iter() {
        if let Some(id) = content_identity(msg)
            && let Some((chars, tokens)) = find_snapshot(&pre_snapshots, id, &mut cursor)
        {
            compressed_chars += chars;
            compressed_tokens += tokens;
        } else {
            let cow = msg.extract_text_cow();
            compressed_chars += cow.len();
            compressed_tokens +=
                estimate_single_message_tokens_with_text(msg, &cow, ModelFamily::Fallback) as usize;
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
