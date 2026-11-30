//! LogCompressor: format-aware build/test log compressor.
//!
//! Inspired by headroom's LogCompressor. Detects common build/test log
//! formats (pytest, npm/jest, cargo, make, generic) and keeps errors,
//! warnings, stack traces, summary lines and section headers, dropping the bulk
//! of passed-test noise.
//!
//! ## Safety
//! - Only operates on `role == "tool"` and `role == "assistant"` messages.
//! - Only operates on content with ≥ `MIN_LOG_LINES` lines.
//! - Only operates when a known log format is detected.
//! - Only applies the compressed output when it is strictly smaller than
//!   the original (never produces a larger message).
//! - Skips content with no scoreable lines (no errors/warnings/summaries/
//!   headers/stack traces).

use crate::text_search::contains_case_insensitive_ascii;
use openproxy_types::OpenAIMessage;
use serde_json::Value;
use std::fmt::Write;

type Messages = Vec<OpenAIMessage>;

const MIN_LOG_LINES: usize = 30;
const MAX_ERRORS: usize = 10;
const ERROR_CONTEXT_LINES: usize = 3;
const MAX_STACK_TRACES: usize = 3;
const STACK_TRACE_MAX_LINES: usize = 20;
const MAX_WARNINGS: usize = 5;
const MAX_TOTAL_LINES: usize = 100;

/// Technique name returned when compression applies.
pub const TECHNIQUE: &str = "lite::log_compressor";

/// Detected build/test log format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LogFormat {
    Pytest,
    NpmJest,
    Cargo,
    Make,
    Generic,
}

/// Line classification used internally for scoring/selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum LineKind {
    Other = 0,
    Error = 1,
    Warning = 2,
    Summary = 3,
    Header = 4,
    StackTrace = 5,
}

impl LineKind {
    fn score(self) -> f32 {
        const SCORES: [f32; 6] = [0.0, 1.0, 0.7, 0.8, 0.5, 0.9];
        SCORES[usize::from(self as u8)]
    }
}

fn compress_single_msg(msg: &mut OpenAIMessage) -> Option<&'static str> {
    if msg.role != "tool" && msg.role != "assistant" {
        return None;
    }
    let text = msg.content.as_ref()?.as_str()?;
    let compressed = compress_log_content(text)?;
    if compressed.len() < text.len() {
        msg.content = Some(Value::String(compressed));
        Some(TECHNIQUE)
    } else {
        None
    }
}

/// Compresses build/test log output (≥ `MIN_LOG_LINES` lines with
/// test-related patterns) in tool results and assistant messages, returning
/// [`TECHNIQUE`] once per message that was actually compressed.
pub fn compress_logs(msgs: &mut Messages) -> Vec<&'static str> {
    msgs.iter_mut().filter_map(compress_single_msg).collect()
}

/// Per-string entry point powering the content router: delegates to
/// `compress_log_content` (which enforces the `MIN_LOG_LINES` floor, the
/// log-format detection and the scoreable-lines check) under the same
/// "strictly smaller than input" guard [`compress_logs`] applies.
pub fn compress_log_string(text: &str) -> Option<(String, &'static str)> {
    compress_log_content(text)
        .filter(|c| c.len() < text.len())
        .map(|c| (c, TECHNIQUE))
}

fn score_lines(lines: &[&str]) -> Option<Vec<LineKind>> {
    let mut kinds = Vec::with_capacity(lines.len());
    let mut has_scoreable = false;
    for &l in lines {
        let kind = classify_line(l);
        if kind.score() > 0.0 {
            has_scoreable = true;
        }
        kinds.push(kind);
    }
    if has_scoreable { Some(kinds) } else { None }
}

fn format_selected_lines(lines: &[&str], selected: &[usize]) -> String {
    let total = lines.len();
    let kept = selected.len();
    let estimated_cap = selected
        .iter()
        .filter_map(|&idx| lines.get(idx))
        .map(|l| l.len() + 1)
        .sum::<usize>()
        + 64;
    let mut out = String::with_capacity(estimated_cap);
    if kept < total {
        let _ = writeln!(out, "[#log_compressed: kept {kept} of {total} lines]");
    }
    let mut first = true;
    for &idx in selected {
        if let Some(line) = lines.get(idx) {
            if !first {
                out.push('\n');
            }
            out.push_str(line);
            first = false;
        }
    }
    out
}

/// Compress a single content string. Returns `None` if not compressible
/// (too short, no log format, no scoreable lines, or no lines selected).
fn compress_log_content(text: &str) -> Option<String> {
    let mut iter = text.lines();
    let mut head = [""; 50];
    let mut head_len = 0usize;
    for line in iter.by_ref().take(50) {
        head[head_len] = line;
        head_len += 1;
    }
    if head_len < MIN_LOG_LINES {
        return None;
    }
    let _format = detect_format(&head[..head_len])?;

    let mut lines = Vec::with_capacity((text.len() / 60 + 1).max(head_len));
    lines.extend_from_slice(&head[..head_len]);
    lines.extend(iter);

    let kinds = score_lines(&lines)?;
    let selected = select_lines(&lines, &kinds);
    if selected.is_empty() {
        return None;
    }
    Some(format_selected_lines(&lines, &selected))
}

fn is_pytest_log(head: &[&str]) -> bool {
    head.iter().any(|l| {
        l.contains("===== test session starts =====")
            || l.contains("PASSED")
            || l.contains("FAILED")
            || l.contains("SKIPPED")
            || l.contains("ERROR")
    })
}

fn is_npm_jest_log(head: &[&str]) -> bool {
    head.iter().any(|l| {
        l.starts_with("PASS ")
            || l.starts_with("FAIL ")
            || l.contains("Test Suites:")
            || l.contains("Tests:")
    })
}

fn is_cargo_log(head: &[&str]) -> bool {
    head.iter().any(|l| {
        (l.starts_with("running ") && l.contains(" test"))
            || l.contains("test result:")
            || l.starts_with("Compiling")
            || l.starts_with("Finished")
    })
}

fn is_make_target_header(l: &str) -> bool {
    if let Some(end) = l.find("]:")
        && let Some(n) = l.strip_prefix("make[")
    {
        let end_idx = end.saturating_sub("make[".len());
        if !n.is_char_boundary(end_idx) {
            return false;
        }
        let target = &n[..end_idx];
        !target.is_empty() && target.chars().all(|c| c.is_ascii_digit())
    } else {
        false
    }
}

fn is_make_log(head: &[&str]) -> bool {
    head.iter().any(|l| {
        is_make_target_header(l)
            || l.contains("Entering directory")
            || l.contains("Leaving directory")
    })
}

fn is_generic_log(head: &[&str]) -> bool {
    const GENERIC_TOKENS: &[&str] = &["error", "fail", "warn", "traceback", "panic", "exception"];
    head.iter()
        .filter(|l| {
            GENERIC_TOKENS
                .iter()
                .any(|t| contains_case_insensitive_ascii(l, t))
        })
        .count()
        >= 5
}

/// Detect log format from the first 50 lines.
fn detect_format(lines: &[&str]) -> Option<LogFormat> {
    let head = &lines[..lines.len().min(50)];
    if is_pytest_log(head) {
        Some(LogFormat::Pytest)
    } else if is_npm_jest_log(head) {
        Some(LogFormat::NpmJest)
    } else if is_cargo_log(head) {
        Some(LogFormat::Cargo)
    } else if is_make_log(head) {
        Some(LogFormat::Make)
    } else if is_generic_log(head) {
        Some(LogFormat::Generic)
    } else {
        None
    }
}

fn is_stack_trace_line(line: &str) -> bool {
    let trimmed = line.trim_start_matches([' ', '\t']);
    if trimmed.len() >= line.len() {
        return false;
    }
    if trimmed.starts_with("at ")
        || trimmed.starts_with("File \"")
        || trimmed.starts_with("frame #")
    {
        return true;
    }
    trimmed
        .strip_prefix('#')
        .is_some_and(|rest| rest.chars().next().is_some_and(|c| c.is_ascii_digit()))
}

fn is_summary_line(line: &str) -> bool {
    const SUMMARY_MARKERS: &[&str] =
        &["test result:", "Test Suites:", "Tests:", "passed", "failed"];
    SUMMARY_MARKERS.iter().any(|m| line.contains(m))
}

fn is_header_line(line: &str) -> bool {
    line.contains("=====")
        || line.contains("-----")
        || line.contains("######")
        || line.starts_with("Running")
        || line.starts_with("Compiling")
}

/// Classify a single line into a `LineKind`.
fn classify_line(line: &str) -> LineKind {
    if is_stack_trace_line(line) {
        LineKind::StackTrace
    } else if contains_error_token(line) {
        LineKind::Error
    } else if contains_case_insensitive_ascii(line, "warn") {
        LineKind::Warning
    } else if is_summary_line(line) {
        LineKind::Summary
    } else if is_header_line(line) {
        LineKind::Header
    } else {
        LineKind::Other
    }
}

/// Whether a line contains an error token (case-insensitive substring match).
fn contains_error_token(line: &str) -> bool {
    const ERROR_TOKENS: &[&str] = &["error", "fatal", "panic", "exception", "traceback", "fail"];
    ERROR_TOKENS
        .iter()
        .any(|t| contains_case_insensitive_ascii(line, t))
}

fn collect_error_indices(kinds: &[LineKind], selected: &mut Vec<usize>) {
    let n = kinds.len();
    let mut error_count = 0;
    for (i, kind) in kinds.iter().enumerate() {
        if *kind == LineKind::Error {
            if error_count >= MAX_ERRORS {
                continue;
            }
            error_count += 1;
            selected.push(i);
            for j in 1..=ERROR_CONTEXT_LINES {
                if i + j < n {
                    selected.push(i + j);
                }
            }
        }
    }
}

fn collect_stack_trace_indices(kinds: &[LineKind], selected: &mut Vec<usize>) {
    let n = kinds.len();
    let mut traces_collected = 0;
    let mut i = 0;
    while i < n {
        if kinds[i] == LineKind::StackTrace {
            let mut end = i;
            while end < n && kinds[end] == LineKind::StackTrace {
                end += 1;
            }
            if traces_collected < MAX_STACK_TRACES {
                let take = (end - i).min(STACK_TRACE_MAX_LINES);
                for j in i..i + take {
                    selected.push(j);
                }
                traces_collected += 1;
            }
            i = end;
        } else {
            i += 1;
        }
    }
}

fn collect_warning_indices(lines: &[&str], kinds: &[LineKind], selected: &mut Vec<usize>) {
    let mut warning_seen: Vec<u64> = Vec::with_capacity(MAX_WARNINGS);
    for (i, (kind, line)) in kinds.iter().zip(lines.iter()).enumerate() {
        if *kind == LineKind::Warning && warning_seen.len() < MAX_WARNINGS {
            let key = hash_dedup_key(line);
            if !warning_seen.contains(&key) {
                selected.push(i);
                warning_seen.push(key);
            }
        }
    }
}

fn collect_summary_and_header_indices(kinds: &[LineKind], selected: &mut Vec<usize>) {
    for (i, kind) in kinds.iter().enumerate() {
        if *kind == LineKind::Summary || *kind == LineKind::Header {
            selected.push(i);
        }
    }
}

/// Select line indices to keep, applying the selection algorithm:
/// 1. Errors (+ context lines after each), capped at MAX_ERRORS.
/// 2. Stack trace runs, each capped at STACK_TRACE_MAX_LINES, at most
///    MAX_STACK_TRACES runs.
/// 3. Top MAX_WARNINGS warnings, deduped by normalized message prefix.
/// 4. All Summary + Header lines.
/// 5. Sort, dedup, truncate to MAX_TOTAL_LINES.
fn select_lines(lines: &[&str], kinds: &[LineKind]) -> Vec<usize> {
    let mut selected: Vec<usize> = Vec::with_capacity(MAX_TOTAL_LINES.min(lines.len()));
    collect_error_indices(kinds, &mut selected);
    collect_stack_trace_indices(kinds, &mut selected);
    collect_warning_indices(lines, kinds, &mut selected);
    collect_summary_and_header_indices(kinds, &mut selected);

    selected.sort_unstable();
    selected.dedup();
    selected.truncate(MAX_TOTAL_LINES);
    selected
}

fn hash_dedup_key(line: &str) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::Hasher;

    let mut hasher = DefaultHasher::new();
    if let Some(byte_idx) = memchr::memchr2(b':', b'=', line.as_bytes()) {
        let sep_end = byte_idx + 1;
        let (prefix, rest) = line.split_at(sep_end);
        hasher.write(prefix.as_bytes());
        hash_normalized_trailing(rest, &mut hasher);
    } else {
        hash_normalized_trailing(line, &mut hasher);
    }
    hasher.write_u8(0xff);
    hasher.finish()
}

fn hash_normalized_trailing<H: std::hash::Hasher>(s: &str, hasher: &mut H) {
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if let Some(next_i) = scan_hex_run(bytes, i)
            .or_else(|| scan_digit_run(bytes, i))
            .or_else(|| scan_path_run(bytes, i))
        {
            hasher.write_u8(b'*');
            i = next_i;
        } else {
            let b = bytes[i];
            if b.is_ascii() {
                hasher.write_u8(b);
                i += 1;
            } else if let Some(ch) = s[i..].chars().next() {
                let len = ch.len_utf8();
                hasher.write(&bytes[i..i + len]);
                i += len;
            } else {
                break;
            }
        }
    }
}

/// Dedup key for a warning line: splits on the first `:` or `=`, then replaces
/// digit runs, hex literals (`0x...`) and paths (`/...`) in the trailing region
/// with `*`, keeping the prefix verbatim. Without a separator the whole line
/// is normalized. That collapses `warning: unused variable at line 12` and
/// `warning: unused variable at line 99` into one bucket.
#[cfg(test)]
fn dedup_key(line: &str) -> String {
    if let Some((byte_idx, ch)) = line.char_indices().find(|&(_, c)| c == ':' || c == '=') {
        let sep_end = byte_idx + ch.len_utf8();
        let (prefix, rest) = line.split_at(sep_end);
        let mut out = String::with_capacity(prefix.len() + rest.len());
        out.push_str(prefix);
        out.push_str(&normalize_trailing(rest));
        out
    } else {
        normalize_trailing(line)
    }
}

fn scan_hex_run(bytes: &[u8], i: usize) -> Option<usize> {
    if bytes.get(i) == Some(&b'0') && bytes.get(i + 1) == Some(&b'x') {
        let mut j = i + 2;
        while j < bytes.len() && bytes[j].is_ascii_hexdigit() {
            j += 1;
        }
        if j > i + 2 {
            return Some(j);
        }
    }
    None
}

fn scan_digit_run(bytes: &[u8], i: usize) -> Option<usize> {
    if bytes.get(i).is_some_and(|b| b.is_ascii_digit()) {
        let mut j = i;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        return Some(j);
    }
    None
}

fn scan_path_run(bytes: &[u8], i: usize) -> Option<usize> {
    if bytes.get(i) == Some(&b'/') {
        let mut j = i;
        while j < bytes.len() {
            let b = bytes[j];
            if b.is_ascii_alphanumeric() || b == b'/' || b == b'.' || b == b'_' || b == b'-' {
                j += 1;
            } else {
                break;
            }
        }
        if j > i + 1 {
            return Some(j);
        }
    }
    None
}

/// Normalize the trailing region of a dedup key: replace digit runs, hex
/// literals, and filesystem paths with `*`. Operates on bytes/char boundaries
/// so it's UTF-8 safe and zero-alloc.
#[cfg(test)]
fn normalize_trailing(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < bytes.len() {
        if let Some(next_i) = scan_hex_run(bytes, i)
            .or_else(|| scan_digit_run(bytes, i))
            .or_else(|| scan_path_run(bytes, i))
        {
            out.push('*');
            i = next_i;
        } else {
            let b = bytes[i];
            if b.is_ascii() {
                out.push(b as char);
                i += 1;
            } else if let Some(ch) = s[i..].chars().next() {
                out.push(ch);
                i += ch.len_utf8();
            } else {
                break;
            }
        }
    }
    out
}

#[cfg(test)]
#[path = "../tests/unit/log_compressor_tests.rs"]
mod tests;
