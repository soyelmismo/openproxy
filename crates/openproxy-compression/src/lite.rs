use crate::text_search::{is_closing_fence, is_valid_json_document, opening_fence};
use crate::visitor::mutate_message_text;
use openproxy_types::OpenAIMessage;
/// 5 técnicas deterministas de compresión ligera (zero semantic change).
///
/// Cada técnica opera sobre `Vec<OpenAIMessage>` y reporta si aplicó cambios.
use std::borrow::Cow;
use std::hash::{DefaultHasher, Hash, Hasher};

type Messages = Vec<OpenAIMessage>;

// Technique 1: Collapse whitespace

fn collapse_msg_whitespace(msg: &mut OpenAIMessage) -> bool {
    mutate_message_text(msg, |text| match normalize_message_whitespace(text) {
        Cow::Borrowed(_) => None,
        Cow::Owned(normalized) => Some(normalized),
    })
}

fn collapse_whitespace_into(msgs: &mut Messages, applied: &mut Vec<&'static str>) {
    for msg in msgs.iter_mut() {
        if collapse_msg_whitespace(msg) {
            applied.push("lite::collapse_whitespace");
        }
    }
}

pub fn collapse_whitespace(msgs: &mut Messages) -> Vec<&'static str> {
    let mut applied = Vec::new();
    collapse_whitespace_into(msgs, &mut applied);
    applied
}

fn process_whitespace_char(
    ch: char,
    out: &mut String,
    newline_run: &mut usize,
    line_start: &mut usize,
) {
    if ch == '\n' {
        *newline_run += 1;
        if *newline_run <= 2 {
            trim_trailing_ws_in_place(out, *line_start);
            out.push('\n');
            *line_start = out.len();
        }
    } else {
        if *newline_run > 0 {
            *newline_run = 0;
            *line_start = out.len();
        }
        out.push(ch);
    }
}

/// Collapse 3+ consecutive newlines to 2 and trim trailing spaces/tabs per
/// line. Single pass, single allocation, `Cow::Borrowed` when already
/// normalized.
fn normalize_message_whitespace(s: &str) -> Cow<'_, str> {
    if !needs_normalization(s) {
        return Cow::Borrowed(s);
    }

    let mut out = String::with_capacity(s.len());
    let mut newline_run: usize = 0;
    let mut line_start: usize = 0;

    for ch in s.chars() {
        process_whitespace_char(ch, &mut out, &mut newline_run, &mut line_start);
    }
    // Trim trailing whitespace of the last line (no trailing newline).
    trim_trailing_ws_in_place(&mut out, line_start);
    Cow::Owned(out)
}

fn check_byte_normalization(
    b: u8,
    newline_run: &mut usize,
    line_has_trailing_ws: &mut bool,
) -> Option<bool> {
    if b == b'\n' {
        if *line_has_trailing_ws || *newline_run >= 2 {
            return Some(true);
        }
        *newline_run += 1;
    } else {
        *newline_run = 0;
        *line_has_trailing_ws = b == b' ' || b == b'\t';
    }
    None
}

/// Quick check: does `s` need normalization? Returns true if there's a
/// 3+ newline run OR any line with trailing whitespace (space/tab before
/// a newline or end-of-string). Single pass, no allocation.
fn needs_normalization(s: &str) -> bool {
    let mut newline_run = 0;
    let mut line_has_trailing_ws = false;
    for &b in s.as_bytes() {
        if let Some(res) = check_byte_normalization(b, &mut newline_run, &mut line_has_trailing_ws)
        {
            return res;
        }
    }
    // Check trailing whitespace on the last line (no newline at EOF).
    line_has_trailing_ws
}

/// Trim trailing space/tab bytes from `out` starting at index `from`.
fn trim_trailing_ws_in_place(out: &mut String, from: usize) {
    let mut end = out.len();
    while end > from {
        let prev = out.as_bytes()[end - 1];
        if prev == b' ' || prev == b'\t' {
            end -= 1;
        } else {
            break;
        }
    }
    out.truncate(end);
}

// Technique 2: Dedup system prompts

fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

fn system_content_hash(msg: &OpenAIMessage) -> Option<u64> {
    match msg.content.as_ref() {
        Some(serde_json::Value::String(s)) if !s.is_empty() => Some(hash_bytes(s.as_bytes())),
        Some(serde_json::Value::Array(arr)) if arr.is_empty() => None,
        Some(v) if !v.is_null() => serde_json::to_string(v)
            .ok()
            .filter(|s| !s.is_empty() && s != "[]")
            .map(|s| hash_bytes(s.as_bytes())),
        _ => None,
    }
}

fn system_content_eq(a: &OpenAIMessage, b: &OpenAIMessage) -> bool {
    match (a.content.as_ref(), b.content.as_ref()) {
        (Some(serde_json::Value::String(sa)), Some(serde_json::Value::String(sb))) => sa == sb,
        (Some(va), Some(vb)) => va == vb,
        _ => false,
    }
}

fn dedup_system_prompt_into(msgs: &mut Messages, applied: &mut Vec<&'static str>) {
    if msgs.iter().filter(|m| m.role == "system").count() <= 1 {
        return;
    }
    let mut seen: Vec<(u64, usize)> = Vec::new();
    let mut write = 0usize;
    for read in 0..msgs.len() {
        if msgs[read].role != "system" {
            seen.clear();
            if write != read {
                msgs.swap(write, read);
            }
            write += 1;
            continue;
        }
        if let Some(hash) = system_content_hash(&msgs[read]) {
            let is_dup = seen
                .iter()
                .any(|&(h, idx)| h == hash && system_content_eq(&msgs[idx], &msgs[read]));
            if is_dup {
                applied.push("lite::dedup_system_prompt");
                continue;
            }
            seen.push((hash, write));
        }
        if write != read {
            msgs.swap(write, read);
        }
        write += 1;
    }
    msgs.truncate(write);
}

pub fn dedup_system_prompt(msgs: &mut Messages) -> Vec<&'static str> {
    let mut applied = Vec::new();
    dedup_system_prompt_into(msgs, &mut applied);
    applied
}

// Technique 3: Compress tool results

const MAX_TOOL_CHARS: usize = 2000;

fn truncate_tool_text(text: &str) -> Option<String> {
    for (total_chars, (i, _)) in text.char_indices().enumerate() {
        if total_chars == MAX_TOOL_CHARS {
            let remaining = text[i..].chars().count();
            return Some(format!("{}…[truncated {} chars]", &text[..i], remaining));
        }
    }
    None
}

pub fn compress_tool_results(msgs: &mut Messages) -> Vec<&'static str> {
    let mut applied = Vec::new();
    for msg in msgs.iter_mut() {
        if msg.role == "tool" && mutate_message_text(msg, truncate_tool_text) {
            applied.push("lite::compress_tool_results");
        }
    }
    applied
}

// Technique 4: Remove redundant consecutive messages

fn message_has_tools(msg: &OpenAIMessage) -> bool {
    msg.tool_calls.is_some() || msg.tool_call_id.is_some()
}

fn messages_are_redundant_duplicates(prev: &OpenAIMessage, curr: &OpenAIMessage) -> bool {
    if message_has_tools(prev) || message_has_tools(curr) {
        return false;
    }
    let prev_content = prev.content.as_ref().and_then(|c| c.as_str()).unwrap_or("");
    let curr_content = curr.content.as_ref().and_then(|c| c.as_str()).unwrap_or("");
    prev.role == curr.role && !prev_content.is_empty() && prev_content == curr_content
}

fn remove_redundant_content_into(msgs: &mut Messages, applied: &mut Vec<&'static str>) {
    if msgs.len() <= 1 {
        return;
    }
    let mut write = 1usize;
    for read in 1..msgs.len() {
        if messages_are_redundant_duplicates(&msgs[write - 1], &msgs[read]) {
            applied.push("lite::remove_redundant");
        } else {
            if write != read {
                msgs.swap(write, read);
            }
            write += 1;
        }
    }
    msgs.truncate(write);
}

pub fn remove_redundant_content(msgs: &mut Messages) -> Vec<&'static str> {
    let mut applied = Vec::new();
    remove_redundant_content_into(msgs, &mut applied);
    applied
}

// Technique 5: Replace image URLs with placeholders

fn extract_data_image_format(url: &str) -> &str {
    let Some(rest) = url.strip_prefix("data:image/") else {
        return "unknown";
    };
    let fmt = rest.split_once(';').map_or(rest, |(f, _)| f);
    if fmt.is_empty() { "unknown" } else { fmt }
}

fn try_replace_image_part(part: &mut serde_json::Value) -> bool {
    let text = {
        let url = part
            .get("image_url")
            .and_then(|v| v.get("url"))
            .and_then(|v| v.as_str());

        let Some(url) = url else {
            return false;
        };
        if !url.starts_with("data:image/") {
            return false;
        }

        format!("[image: {}]", extract_data_image_format(url))
    };

    let Some(obj) = part.as_object_mut() else {
        return false;
    };

    obj.clear();
    obj.insert(
        "type".to_string(),
        serde_json::Value::String("text".to_string()),
    );
    obj.insert("text".to_string(), serde_json::Value::String(text));

    true
}

pub fn replace_image_urls(msgs: &mut Messages) -> Vec<&'static str> {
    let mut applied = Vec::new();
    for msg in msgs.iter_mut() {
        let Some(parts) = msg.content.as_mut().and_then(|c| c.as_array_mut()) else {
            continue;
        };
        for part in parts.iter_mut() {
            if try_replace_image_part(part) {
                applied.push("lite::replace_image");
            }
        }
    }
    applied
}

// Technique 6: Clean invisible unicode & BOM

#[inline]
fn has_invisible_or_crlf(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == 0 || b == b'\r' {
            return true;
        }
        if b == 0xE2
            && i + 2 < bytes.len()
            && bytes[i + 1] == 0x80
            && (0x8B..=0x8D).contains(&bytes[i + 2])
        {
            return true;
        }
        if b == 0xEF && i + 2 < bytes.len() && bytes[i + 1] == 0xBB && bytes[i + 2] == 0xBF {
            return true;
        }
        i += 1;
    }
    false
}

fn clean_text_unicode(text: &str) -> Option<String> {
    if !has_invisible_or_crlf(text) {
        return None;
    }
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push('\n');
            }
            '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{FEFF}' | '\0' => {}
            other => out.push(other),
        }
    }
    if out != text { Some(out) } else { None }
}

fn clean_invisible_unicode_into(msgs: &mut Messages, applied: &mut Vec<&'static str>) {
    for msg in msgs.iter_mut() {
        if mutate_message_text(msg, clean_text_unicode) {
            applied.push("lite::clean_unicode");
        }
    }
}

pub fn clean_invisible_unicode(msgs: &mut Messages) -> Vec<&'static str> {
    let mut applied = Vec::new();
    clean_invisible_unicode_into(msgs, &mut applied);
    applied
}

// Technique 7: Strip ANSI escape sequences

fn strip_ansi_escapes_into(msgs: &mut Messages, applied: &mut Vec<&'static str>) {
    for msg in msgs.iter_mut() {
        if mutate_message_text(msg, |text| match crate::text_search::strip_ansi_csi(text) {
            Cow::Borrowed(_) => None,
            Cow::Owned(stripped) => Some(stripped),
        }) {
            applied.push("lite::strip_ansi");
        }
    }
}

pub fn strip_ansi_escapes(msgs: &mut Messages) -> Vec<&'static str> {
    let mut applied = Vec::new();
    strip_ansi_escapes_into(msgs, &mut applied);
    applied
}

// Technique 8: Compact formatted multiline JSON

fn minify_json(json: &str) -> String {
    let mut out = String::with_capacity(json.len());
    let mut in_string = false;
    let mut escaped = false;

    for ch in json.chars() {
        if in_string {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
        } else if ch == '"' {
            in_string = true;
            out.push(ch);
        } else if !ch.is_ascii_whitespace() {
            out.push(ch);
        }
    }

    out
}

fn is_json_candidate(trimmed: &str) -> bool {
    let has_delims = (trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']'));
    has_delims && (trimmed.contains('\n') || trimmed.contains("  "))
}

fn try_compact_json_text(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if !is_json_candidate(trimmed) {
        return None;
    }
    if serde_json::from_str::<&serde_json::value::RawValue>(trimmed).is_err() {
        return None;
    }
    let minified = minify_json(trimmed);
    if minified.len() < text.len() {
        Some(minified)
    } else {
        None
    }
}

fn compact_json_into(msgs: &mut Messages, applied: &mut Vec<&'static str>) {
    for msg in msgs.iter_mut() {
        if mutate_message_text(msg, try_compact_json_text) {
            applied.push("lite::compact_json");
        }
    }
}

pub fn compact_json(msgs: &mut Messages) -> Vec<&'static str> {
    let mut applied = Vec::new();
    compact_json_into(msgs, &mut applied);
    applied
}

// Technique 9: Collapse decorative ASCII separators

fn collapse_ascii_separators_into(msgs: &mut Messages, applied: &mut Vec<&'static str>) {
    for msg in msgs.iter_mut() {
        if mutate_message_text(msg, try_collapse_separator_runs) {
            applied.push("lite::collapse_separators");
        }
    }
}

pub fn collapse_ascii_separators(msgs: &mut Messages) -> Vec<&'static str> {
    let mut applied = Vec::new();
    collapse_ascii_separators_into(msgs, &mut applied);
    applied
}

#[inline]
fn is_separator_byte(b: u8) -> bool {
    matches!(b, b'-' | b'=' | b'*' | b'#' | b'_' | b'~')
}

fn has_long_separator_run(bytes: &[u8]) -> bool {
    if bytes.len() < 12 {
        return false;
    }
    let mut prev = 0u8;
    let mut count = 0usize;
    for &b in bytes {
        if b == prev && is_separator_byte(b) {
            count += 1;
            if count >= 12 {
                return true;
            }
        } else {
            prev = b;
            count = 1;
        }
    }
    false
}

fn flush_char_run(out: &mut String, ch: char, count: usize) {
    const SEPS: [char; 6] = ['-', '=', '*', '#', '_', '~'];
    let repeat_count = if SEPS.contains(&ch) && count >= 12 {
        10
    } else {
        count
    };
    for _ in 0..repeat_count {
        out.push(ch);
    }
}

fn collapse_separator_runs_line(out: &mut String, line: &str) {
    if !has_long_separator_run(line.as_bytes()) {
        out.push_str(line);
        return;
    }
    let mut cur_char: Option<char> = None;
    let mut cur_count: usize = 0;

    for ch in line.chars() {
        if cur_char == Some(ch) {
            cur_count += 1;
        } else {
            if let Some(prev_ch) = cur_char {
                flush_char_run(out, prev_ch, cur_count);
            }
            cur_char = Some(ch);
            cur_count = 1;
        }
    }
    if let Some(prev_ch) = cur_char {
        flush_char_run(out, prev_ch, cur_count);
    }
}

fn try_collapse_separator_runs(s: &str) -> Option<String> {
    if !has_long_separator_run(s.as_bytes()) || is_valid_json_document(s) {
        return None;
    }

    let mut out = String::with_capacity(s.len());
    let mut active_fence: Option<char> = None;

    for line in s.split_inclusive('\n') {
        if let Some(fence) = active_fence {
            out.push_str(line);
            if is_closing_fence(line, fence) {
                active_fence = None;
            }
        } else if let Some(fence) = opening_fence(line) {
            active_fence = Some(fence);
            out.push_str(line);
        } else {
            collapse_separator_runs_line(&mut out, line);
        }
    }
    if out == s { None } else { Some(out) }
}

/// Aplica las técnicas deterministas y 100% lossless (zero semantic loss):
/// zero-width/BOM/null cleanup and CRLF normalization, ANSI escape removal,
/// trailing-whitespace and 3+ newline collapsing, repeated 80-char separator
/// shrinking, multiline JSON minification, duplicate system-prompt removal and
/// consecutive duplicate message removal.
#[derive(Default)]
struct LiteTextFlags {
    has_unicode: bool,
    has_ansi: bool,
    has_ws: bool,
    has_sep: bool,
    has_json_hint: bool,
}

impl LiteTextFlags {
    #[inline]
    const fn is_clean(&self) -> bool {
        !(self.has_unicode || self.has_ansi || self.has_ws || self.has_sep || self.has_json_hint)
    }
}

/// Single-pass byte pre-scan detecting whether a message text needs any of the
/// 5 per-message lite normalizations (zero allocations on already-clean text).
fn scan_lite_text_flags(s: &str) -> LiteTextFlags {
    let bytes = s.as_bytes();
    let mut flags = LiteTextFlags::default();
    let mut newline_run = 0usize;
    let mut line_has_trailing_ws = false;
    let mut sep_prev = 0u8;
    let mut sep_run = 0usize;
    let mut has_newline_or_double_space = false;
    let mut prev_space = false;

    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];

        // 1. Invisible unicode / BOM / CR / NUL
        if !flags.has_unicode
            && (b == 0
                || b == b'\r'
                || (b == 0xE2
                    && i + 2 < bytes.len()
                    && bytes[i + 1] == 0x80
                    && (0x8B..=0x8D).contains(&bytes[i + 2]))
                || (b == 0xEF
                    && i + 2 < bytes.len()
                    && bytes[i + 1] == 0xBB
                    && bytes[i + 2] == 0xBF))
        {
            flags.has_unicode = true;
        }

        // 2. ANSI ESC
        if b == 0x1B {
            flags.has_ansi = true;
        }

        // 3. Whitespace (3+ newlines or trailing space/tab before newline)
        if !flags.has_ws {
            if b == b'\n' {
                if line_has_trailing_ws || newline_run >= 2 {
                    flags.has_ws = true;
                }
                newline_run += 1;
            } else {
                newline_run = 0;
                line_has_trailing_ws = b == b' ' || b == b'\t';
            }
        }

        // 4. Long decorative ASCII separator run (>= 12)
        if !flags.has_sep {
            if b == sep_prev && is_separator_byte(b) {
                sep_run += 1;
                if sep_run >= 12 {
                    flags.has_sep = true;
                }
            } else {
                sep_prev = b;
                sep_run = 1;
            }
        }

        // 5. Multiline / double-space JSON hint
        if !has_newline_or_double_space {
            if b == b'\n' || (b == b' ' && prev_space) {
                has_newline_or_double_space = true;
            }
            prev_space = b == b' ';
        }

        i += 1;
    }

    if line_has_trailing_ws {
        flags.has_ws = true;
    }
    if has_newline_or_double_space {
        let trimmed = s.trim();
        flags.has_json_hint = (trimmed.starts_with('{') && trimmed.ends_with('}'))
            || (trimmed.starts_with('[') && trimmed.ends_with(']'));
    }

    flags
}

fn apply_lite_text_passes_into(msgs: &mut Messages, applied: &mut Vec<&'static str>) {
    for msg in msgs.iter_mut() {
        let mut hit_unicode = false;
        let mut hit_ansi = false;
        let mut hit_ws = false;
        let mut hit_sep = false;
        let mut hit_json = false;

        mutate_message_text(msg, |text| {
            let flags = scan_lite_text_flags(text);
            if flags.is_clean() {
                return None;
            }

            let mut cur = Cow::Borrowed(text);
            let mut mutated_early = false;

            if flags.has_unicode
                && let Some(cleaned) = clean_text_unicode(&cur)
            {
                cur = Cow::Owned(cleaned);
                hit_unicode = true;
                mutated_early = true;
            }

            if flags.has_ansi
                && let Cow::Owned(stripped) = crate::text_search::strip_ansi_csi(&cur)
            {
                cur = Cow::Owned(stripped);
                hit_ansi = true;
                mutated_early = true;
            }

            if (flags.has_ws || mutated_early)
                && let Cow::Owned(normalized) = normalize_message_whitespace(&cur)
            {
                cur = Cow::Owned(normalized);
                hit_ws = true;
            }

            if (flags.has_sep || mutated_early)
                && let Some(collapsed) = try_collapse_separator_runs(&cur)
            {
                cur = Cow::Owned(collapsed);
                hit_sep = true;
            }

            if (flags.has_json_hint || mutated_early)
                && let Some(minified) = try_compact_json_text(&cur)
            {
                cur = Cow::Owned(minified);
                hit_json = true;
            }

            match cur {
                Cow::Borrowed(_) => None,
                Cow::Owned(s) => Some(s),
            }
        });

        for (hit, name) in [
            (hit_unicode, "lite::clean_unicode"),
            (hit_ansi, "lite::strip_ansi"),
            (hit_ws, "lite::collapse_whitespace"),
            (hit_sep, "lite::collapse_separators"),
            (hit_json, "lite::compact_json"),
        ] {
            if hit {
                applied.push(name);
            }
        }
    }
}

fn message_needs_lite_text(msg: &OpenAIMessage) -> bool {
    match &msg.content {
        Some(serde_json::Value::String(s)) => !scan_lite_text_flags(s).is_clean(),
        Some(serde_json::Value::Array(parts)) => parts.iter().any(|part| match part {
            serde_json::Value::Object(obj) => obj
                .get("text")
                .and_then(serde_json::Value::as_str)
                .or_else(|| obj.get("content").and_then(serde_json::Value::as_str))
                .is_some_and(|s| !scan_lite_text_flags(s).is_clean()),
            serde_json::Value::String(s) => !scan_lite_text_flags(s).is_clean(),
            _ => false,
        }),
        _ => false,
    }
}

/// Fast zero-allocation pre-check returning `true` only if `apply_lite` may
/// modify at least one message. Used to skip BPE tokenization on clean prompts.
pub(crate) fn needs_any_lite_compression(msgs: &[OpenAIMessage]) -> bool {
    if msgs.iter().any(message_needs_lite_text)
        || msgs
            .windows(2)
            .any(|w| messages_are_redundant_duplicates(&w[0], &w[1]))
    {
        return true;
    }
    if msgs.iter().filter(|m| m.role == "system").count() <= 1 {
        return false;
    }
    let mut seen: Vec<(u64, usize)> = Vec::new();
    for (idx, msg) in msgs.iter().enumerate() {
        if msg.role != "system" {
            seen.clear();
        } else if let Some(h) = system_content_hash(msg) {
            if seen
                .iter()
                .any(|&(ph, i)| ph == h && system_content_eq(&msgs[i], msg))
            {
                return true;
            }
            seen.push((h, idx));
        }
    }
    false
}

pub fn apply_lite(msgs: &mut Messages) -> Vec<&'static str> {
    let mut all: Vec<&'static str> = Vec::new();
    apply_lite_text_passes_into(msgs, &mut all);
    dedup_system_prompt_into(msgs, &mut all);
    remove_redundant_content_into(msgs, &mut all);
    all
}

#[cfg(test)]
#[path = "../tests/unit/lite_tests.rs"]
mod tests;
