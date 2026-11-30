//! `ContentDetector` + `ContentRouter`: shape-based dispatch to compressors.
//!
//! Inspired by headroom's `ContentDetector` + `ContentRouter`. Instead of
//! routing by the CLI command that produced the content (which the existing
//! `rtk` module already does), this module inspects the *shape* of a content
//! string and dispatches it to the appropriate compressor
//! ([`crate::compression::smart_crusher`] for JSON arrays,
//! [`crate::compression::diff_compressor`] for git diffs,
//! [`crate::compression::log_compressor`] for build/test output, etc.).
//!
//! [`detect`] is a pure shape check (regex / first-N-lines scan) and never
//! invokes a compressor. [`route_content`] detects, then hands the string to
//! the matching compressor's string-level entry point. It returns
//! `Some((compressed, technique))` only when a compressor applied and produced
//! strictly smaller output; otherwise `None`, and the caller keeps the
//! original content.
//!
//! ## Detection order
//!
//! The [`detect`] order is most-specific-first so that, e.g., a git diff
//! embedded in a larger build log is still classified as a [`GitDiff`]. The
//! order is:
//!
//! 1. [`ContentType::JsonArray`] — leading `[` + parses as a ≥5-element
//!    JSON array.
//! 2. [`ContentType::GitDiff`] — `diff --git` or a strict `@@ -a,b +c,d @@`
//!    hunk header in the first 10 lines.
//! 3. [`ContentType::BuildOutput`] — ≥2 of {pytest, cargo, jest, make,
//!    generic-error} patterns match in the first 50 lines.
//! 4. [`ContentType::SearchResults`] — ≥3 lines look like
//!    `path:line:content` (grep/ripgrep).
//! 5. [`ContentType::Tabular`] — CSV header (≥2 commas, few spaces) or a
//!    markdown table separator (`|---`) in the first 5 lines.
//! 6. [`ContentType::SourceCode`] — first non-empty line is an import-like
//!    prefix, or ≥3 lines match structural keywords (`fn `, `class `, …).
//! 7. [`ContentType::PlainText`] — fallback.
//!
//! [`GitDiff`]: ContentType::GitDiff

use crate::diff_compressor::HUNK_HEADER_RE;
use crate::visitor::mutate_message_text;
use crate::{diff_compressor, log_compressor, smart_crusher};
use openproxy_types::OpenAIMessage;
use regex::Regex;
use std::sync::LazyLock;

/// Detected content type based on content shape (not command).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentType {
    /// A JSON array of homogeneous objects (API response, DB rows, …).
    JsonArray,
    /// `git diff` output (`diff --git` / `@@ -a,b +c,d @@`).
    GitDiff,
    /// Build / test runner output (pytest, cargo, jest, make, …).
    BuildOutput,
    /// Source code in a recognized language.
    SourceCode,
    /// `path:line:content` output from grep / ripgrep.
    SearchResults,
    /// CSV header or markdown table.
    Tabular,
    /// Anything else — no compressor applies.
    PlainText,
}

// Detection regexes, compiled once via `std::sync::LazyLock` and reused across
// calls. `^`-anchored patterns get the line as the whole search string, so they
// need no `(?m)` flag.

/// `^path:line:` pattern from grep / ripgrep output.
static SEARCH_RESULT_RE: LazyLock<Regex> =
    LazyLock::new(|| openproxy_types::static_regex!(r"^[\w/.\-]+:\d+:"));

/// Source-code structural keywords: `fn `, `func `, `def `, `class `, etc.
static SOURCE_KEYWORD_RE: LazyLock<Regex> = LazyLock::new(|| {
    openproxy_types::static_regex!(
        r"(fn |func |def |class |struct |enum |interface |public |private |protected )"
    )
});

/// Source-code import-like first line: `import `, `from `, `use `,
/// `package `, `#include `, `require(`.
static SOURCE_IMPORT_RE: LazyLock<Regex> = LazyLock::new(|| {
    openproxy_types::static_regex!(r"^(import |from |use |package |#include |require\()")
});

/// Generic error/warn/etc. token (case-insensitive) used by the
/// "≥5 matching lines" sub-rule of BuildOutput detection.
static GENERIC_ERROR_RE: LazyLock<Regex> = LazyLock::new(|| {
    openproxy_types::static_regex!(r"(?i)(error|fail|warn|traceback|panic|exception)")
});

/// `^make[N]:` (N is digits).
static MAKE_RE: LazyLock<Regex> =
    LazyLock::new(|| openproxy_types::static_regex!(r"^make\[\d+\]:"));

/// `^running N tests` (cargo).
static CARGO_RUNNING_RE: LazyLock<Regex> =
    LazyLock::new(|| openproxy_types::static_regex!(r"^running \d+ tests"));

/// Maximum lines scanned for detection. Sub-scans (git diff, build output,
/// tabular) apply their own smaller windows via `.take(N)`. 200 lines covers
/// typical test output (header, body, errors, summary).
const DETECT_SCAN_LINES: usize = 200;

/// Minimum array length for `ContentType::JsonArray` (matches
/// `smart_crusher::MIN_ITEMS`).
const JSON_ARRAY_MIN_ITEMS: usize = 5;

/// Detect the content type of a text string. Precedence follows the
/// [module docs](self). The scan is bounded to [`DETECT_SCAN_LINES`], so cost
/// scales with the truncated input, not the full content size.
pub fn detect(content: &str) -> ContentType {
    if is_json_array(content) {
        return ContentType::JsonArray;
    }
    if is_git_diff(content) {
        return ContentType::GitDiff;
    }
    if is_build_output(content) {
        return ContentType::BuildOutput;
    }
    if is_search_results(content) {
        return ContentType::SearchResults;
    }
    if is_tabular(content) {
        return ContentType::Tabular;
    }
    if is_source_code(content) {
        return ContentType::SourceCode;
    }
    ContentType::PlainText
}

/// Route a message's content to its compressor, returning
/// `Some((compressed, technique))` only when the output is strictly smaller.
///
/// [`ContentType::SearchResults`], [`ContentType::Tabular`],
/// [`ContentType::SourceCode`] and [`ContentType::PlainText`] have no
/// shape-specific compressor and return `None`.
pub fn route_content(content: &str) -> Option<(String, &'static str)> {
    if content.trim_start().starts_with('[')
        && let Ok(res) = smart_crusher::try_route_json_array(content)
    {
        return res;
    }
    if is_git_diff(content) {
        return diff_compressor::compress_diff_string(content);
    }
    if is_build_output(content) {
        return log_compressor::compress_log_string(content);
    }
    None
}

pub(crate) fn route_single_message(msg: &mut OpenAIMessage) -> Option<String> {
    if msg.role != "tool" && msg.role != "assistant" {
        return None;
    }

    let mut applied_tech = None;
    let mutated = mutate_message_text(msg, |content_str| {
        if content_str.len() < 500 {
            return None;
        }
        if let Some((compressed, technique)) = route_content(content_str)
            && compressed.len() < content_str.len()
        {
            applied_tech = Some(technique.to_string());
            return Some(compressed);
        }
        None
    });

    if mutated { applied_tech } else { None }
}

/// Content-shape routing: for each tool/assistant message, detect the
/// content type and dispatch to the appropriate compressor (SmartCrusher
/// for JSON arrays, LogCompressor for build logs, DiffCompressor for
/// git diffs).
pub fn apply_content_routing(messages: &mut [OpenAIMessage]) -> Vec<String> {
    messages
        .iter_mut()
        .filter_map(route_single_message)
        .collect()
}

// Per-type detectors

/// Zero-allocation JSON array length counter via `serde::de::Visitor` +
/// `serde::de::IgnoredAny`.
struct JsonArrayLen(usize);

impl<'de> serde::Deserialize<'de> for JsonArrayLen {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct SeqCountVisitor;

        impl<'de> serde::de::Visitor<'de> for SeqCountVisitor {
            type Value = usize;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a JSON array")
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: serde::de::SeqAccess<'de>,
            {
                let mut count = 0usize;
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {
                    count += 1;
                }
                Ok(count)
            }
        }

        deserializer.deserialize_seq(SeqCountVisitor).map(Self)
    }
}

/// `JsonArray`: first non-whitespace char is `[` *and* the string parses as
/// a JSON array with ≥ [`JSON_ARRAY_MIN_ITEMS`] items (zero DOM allocations).
fn is_json_array(content: &str) -> bool {
    let trimmed = content.trim_start();
    if !trimmed.starts_with('[') {
        return false;
    }
    matches!(
        serde_json::from_str::<JsonArrayLen>(content),
        Ok(JsonArrayLen(count)) if count >= JSON_ARRAY_MIN_ITEMS
    )
}

/// `GitDiff`: first 10 lines contain `diff --git` OR a strict
/// `@@ -\d+,\d+ \+\d+,\d+ @@` hunk header.
fn is_git_diff(content: &str) -> bool {
    content
        .lines()
        .take(10)
        .any(|l| l.starts_with("diff --git ") || HUNK_HEADER_RE.is_match(l))
}

/// `BuildOutput`: first 50 lines match ≥2 of these patterns:
/// - pytest: line contains `===== test session starts =====`
/// - cargo: line matches `^running \d+ tests` or starts with `test result:`
/// - jest: line starts with `PASS ` or `FAIL `, or contains `Test Suites:`
/// - make: line matches `^make[N]:`
/// - generic: ≥5 lines match `(error|fail|warn|traceback|panic|exception)`
///   (case-insensitive).
fn is_build_output(content: &str) -> bool {
    // Scan up to 200 lines for build-output patterns — test output
    // often has a header in the first few lines and errors/summaries
    // at the end, so scanning only 50 lines misses the error signals.
    let mut has_pytest = false;
    let mut has_cargo = false;
    let mut has_jest = false;
    let mut has_make = false;
    let mut generic_count = 0;

    for l in content.lines().take(200) {
        if !has_pytest && l.contains("===== test session starts =====") {
            has_pytest = true;
        }
        if !has_cargo && (CARGO_RUNNING_RE.is_match(l) || l.starts_with("test result:")) {
            has_cargo = true;
        }
        if !has_jest
            && (l.starts_with("PASS ") || l.starts_with("FAIL ") || l.contains("Test Suites:"))
        {
            has_jest = true;
        }
        if !has_make && MAKE_RE.is_match(l) {
            has_make = true;
        }
        if GENERIC_ERROR_RE.is_match(l) {
            generic_count += 1;
        }

        let specific_matches = usize::from(has_pytest)
            + usize::from(has_cargo)
            + usize::from(has_jest)
            + usize::from(has_make);
        if specific_matches >= 2 || (specific_matches >= 1 && generic_count >= 5) {
            return true;
        }
    }

    let specific_matches = usize::from(has_pytest)
        + usize::from(has_cargo)
        + usize::from(has_jest)
        + usize::from(has_make);
    specific_matches >= 2 || (specific_matches >= 1 && generic_count >= 5)
}

/// `SearchResults`: ≥3 lines match `^[\w/.\-]+:\d+:` (the grep/ripgrep
/// `path:line:content` shape). Scans the (already first-100-lines) head.
fn is_search_results(content: &str) -> bool {
    let mut count = 0;
    for l in content.lines().take(DETECT_SCAN_LINES) {
        if SEARCH_RESULT_RE.is_match(l) {
            count += 1;
            if count >= 3 {
                return true;
            }
        }
    }
    false
}

/// `Tabular`: first line looks like a CSV header (≥2 commas, no prose) OR a
/// markdown table separator (`|---`) appears in the first 5 lines.
///
/// "No prose" is approximated as `space_count <= comma_count` — a real CSV
/// header like `id,name,email` has 0 spaces and 2 commas, while a sentence
/// like `Hello, world. How are you, today?` has 4 spaces and 2 commas.
///
/// Lines starting with `[` or `{` are excluded from the CSV check so that a
/// single-line JSON array/object literal (which can have many commas and no
/// spaces) is not mistaken for a CSV header. JSON shapes are handled by
/// [`is_json_array`] upstream.
fn is_tabular(content: &str) -> bool {
    if let Some(first) = content.lines().next() {
        let trimmed = first.trim_start();
        // Don't confuse a JSON array/object literal with a CSV header.
        if !trimmed.starts_with('[') && !trimmed.starts_with('{') {
            let comma_count = first.matches(',').count();
            let space_count = first.matches(' ').count();
            if comma_count >= 2 && space_count <= comma_count {
                return true;
            }
        }
    }
    // Markdown table: a separator line containing `|---` (covers
    // `|---|---|`, `| --- | --- |`, `|:---|:---|` via the leading pipe).
    content.lines().take(5).any(|l| l.contains("|---"))
}

/// `SourceCode`: first non-empty line starts with an import-like prefix
/// (`import `, `from `, `use `, `package `, `#include `, `require(`) OR ≥3
/// lines match a structural keyword (`fn `, `func `, `def `, `class `,
/// `struct `, `enum `, `interface `, `public `, `private `, `protected `).
fn is_source_code(content: &str) -> bool {
    // First non-empty line check: starts with `import `, `use `, etc.
    if let Some(first) = content
        .lines()
        .take(DETECT_SCAN_LINES)
        .find(|l| !l.trim().is_empty())
        && SOURCE_IMPORT_RE.is_match(first)
    {
        return true;
    }
    // Structural keyword density check.
    let mut keyword_matches = 0;
    for l in content.lines().take(DETECT_SCAN_LINES) {
        if SOURCE_KEYWORD_RE.is_match(l) {
            keyword_matches += 1;
            if keyword_matches >= 3 {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
#[path = "../tests/unit/content_router.rs"]
mod tests;
