use crate::text_search::{is_closing_fence, is_valid_json_document, opening_fence};
use crate::visitor::mutate_message_text;
use openproxy_types::OpenAIMessage;
/// 5 técnicas deterministas de compresión ligera (zero semantic change).
///
/// Cada técnica opera sobre `Vec<OpenAIMessage>` y reporta si aplicó cambios.
use std::borrow::Cow;
use std::hash::{DefaultHasher, Hash, Hasher};

type Messages = Vec<OpenAIMessage>;

fn apply_text_pass(
    msgs: &mut Messages,
    tag: &'static str,
    mut f: impl FnMut(&str) -> Option<String>,
) -> Vec<&'static str> {
    let mut applied = Vec::new();
    for msg in msgs.iter_mut() {
        if mutate_message_text(msg, &mut f) {
            applied.push(tag);
        }
    }
    applied
}

// Technique 1: Collapse whitespace

pub fn collapse_whitespace(msgs: &mut Messages) -> Vec<&'static str> {
    apply_text_pass(
        msgs,
        "lite::collapse_whitespace",
        |text| match normalize_message_whitespace(text) {
            Cow::Borrowed(_) => None,
            Cow::Owned(normalized) => Some(normalized),
        },
    )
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

struct HashWriter<'a>(&'a mut DefaultHasher);

impl std::io::Write for HashWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.write(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn hash_bytes(bytes: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    hasher.finish()
}

fn system_content_hash(msg: &OpenAIMessage) -> Option<u64> {
    match msg.content.as_ref() {
        Some(serde_json::Value::String(s)) if !s.is_empty() => Some(hash_bytes(s.as_bytes())),
        Some(serde_json::Value::Array(arr)) if arr.is_empty() => None,
        Some(v) if !v.is_null() => {
            let mut hasher = DefaultHasher::new();
            serde_json::to_writer(HashWriter(&mut hasher), v).ok()?;
            Some(hasher.finish())
        }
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

#[inline]
fn has_consecutive_system_msgs(msgs: &[OpenAIMessage]) -> bool {
    msgs.windows(2)
        .any(|w| w[0].role == "system" && w[1].role == "system")
}

#[inline]
fn is_seen_system_dup(
    seen: &[(u64, usize)],
    msgs: &[OpenAIMessage],
    hash: u64,
    candidate: &OpenAIMessage,
) -> bool {
    seen.iter()
        .any(|&(h, idx)| h == hash && system_content_eq(&msgs[idx], candidate))
}

fn dedup_system_prompt_into(msgs: &mut Messages, applied: &mut Vec<&'static str>) {
    if !has_consecutive_system_msgs(msgs) {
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
            if is_seen_system_dup(&seen, msgs, hash, &msgs[read]) {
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
fn is_invisible_or_crlf_at(bytes: &[u8], i: usize) -> bool {
    let b = bytes[i];
    b == 0
        || b == b'\r'
        || (b == 0xE2
            && i + 2 < bytes.len()
            && bytes[i + 1] == 0x80
            && (0x8B..=0x8D).contains(&bytes[i + 2]))
        || (b == 0xEF && i + 2 < bytes.len() && bytes[i + 1] == 0xBB && bytes[i + 2] == 0xBF)
}

#[inline]
fn has_invisible_or_crlf(text: &str) -> bool {
    let bytes = text.as_bytes();
    (0..bytes.len()).any(|i| is_invisible_or_crlf_at(bytes, i))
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
    // `has_invisible_or_crlf` only matches valid UTF-8 sequences that are
    // strictly removed or rewritten above, so `out` always differs from `text`.
    Some(out)
}

pub fn clean_invisible_unicode(msgs: &mut Messages) -> Vec<&'static str> {
    apply_text_pass(msgs, "lite::clean_unicode", clean_text_unicode)
}

// Technique 7: Strip ANSI escape sequences

pub fn strip_ansi_escapes(msgs: &mut Messages) -> Vec<&'static str> {
    apply_text_pass(
        msgs,
        "lite::strip_ansi",
        |text| match crate::text_search::strip_ansi_csi(text) {
            Cow::Borrowed(_) => None,
            Cow::Owned(stripped) => Some(stripped),
        },
    )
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

pub fn compact_json(msgs: &mut Messages) -> Vec<&'static str> {
    apply_text_pass(msgs, "lite::compact_json", try_compact_json_text)
}

// Technique 9: Collapse decorative ASCII separators

pub fn collapse_ascii_separators(msgs: &mut Messages) -> Vec<&'static str> {
    apply_text_pass(
        msgs,
        "lite::collapse_separators",
        try_collapse_separator_runs,
    )
}

const SEP_MASK: u128 = (1u128 << b'-')
    | (1u128 << b'=')
    | (1u128 << b'*')
    | (1u128 << b'#')
    | (1u128 << b'_')
    | (1u128 << b'~');

#[inline]
const fn is_separator_byte(b: u8) -> bool {
    b < 128 && ((SEP_MASK >> b) & 1) != 0
}

#[inline]
fn step_separator_run(b: u8, prev: &mut u8, run: &mut usize) -> bool {
    if b == *prev && is_separator_byte(b) {
        *run += 1;
        *run >= 12
    } else {
        *prev = b;
        *run = 1;
        false
    }
}

fn has_long_separator_run(bytes: &[u8]) -> bool {
    if bytes.len() < 12 {
        return false;
    }
    let mut prev = 0u8;
    let mut count = 0usize;
    bytes
        .iter()
        .any(|&b| step_separator_run(b, &mut prev, &mut count))
}

fn flush_char_run(out: &mut String, ch: char, count: usize) {
    let repeat_count = if ch.is_ascii() && is_separator_byte(ch as u8) && count >= 12 {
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
#[derive(Copy, Clone, Default)]
struct LiteTextFlags(u8);

impl LiteTextFlags {
    const UNICODE: u8 = 1 << 0;
    const ANSI: u8 = 1 << 1;
    const WS: u8 = 1 << 2;
    const SEP: u8 = 1 << 3;
    const JSON_HINT: u8 = 1 << 4;

    #[inline]
    const fn is_clean(self) -> bool {
        self.0 == 0
    }

    #[inline]
    const fn has(self, bit: u8) -> bool {
        (self.0 & bit) != 0
    }

    #[inline]
    fn set(&mut self, bit: u8) {
        self.0 |= bit;
    }
}

const LITE_TEXT_PASS_TAGS: [(u8, &str); 5] = [
    (LiteTextFlags::UNICODE, "lite::clean_unicode"),
    (LiteTextFlags::ANSI, "lite::strip_ansi"),
    (LiteTextFlags::WS, "lite::collapse_whitespace"),
    (LiteTextFlags::SEP, "lite::collapse_separators"),
    (LiteTextFlags::JSON_HINT, "lite::compact_json"),
];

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

    for (i, &b) in bytes.iter().enumerate() {
        // 1. Invisible unicode / BOM / CR / NUL
        if !flags.has(LiteTextFlags::UNICODE) && is_invisible_or_crlf_at(bytes, i) {
            flags.set(LiteTextFlags::UNICODE);
        }

        // 2. ANSI ESC
        if b == 0x1B {
            flags.set(LiteTextFlags::ANSI);
        }

        // 3. Whitespace (3+ newlines or trailing space/tab before newline)
        if !flags.has(LiteTextFlags::WS)
            && check_byte_normalization(b, &mut newline_run, &mut line_has_trailing_ws)
                == Some(true)
        {
            flags.set(LiteTextFlags::WS);
        }

        // 4. Long decorative ASCII separator run (>= 12)
        if !flags.has(LiteTextFlags::SEP) && step_separator_run(b, &mut sep_prev, &mut sep_run) {
            flags.set(LiteTextFlags::SEP);
        }

        // 5. Multiline / double-space JSON hint
        if !has_newline_or_double_space {
            if b == b'\n' || (b == b' ' && prev_space) {
                has_newline_or_double_space = true;
            }
            prev_space = b == b' ';
        }
    }

    if line_has_trailing_ws {
        flags.set(LiteTextFlags::WS);
    }
    if has_newline_or_double_space {
        let trimmed = s.trim();
        if (trimmed.starts_with('{') && trimmed.ends_with('}'))
            || (trimmed.starts_with('[') && trimmed.ends_with(']'))
        {
            flags.set(LiteTextFlags::JSON_HINT);
        }
    }

    flags
}

fn apply_lite_text_passes_into(msgs: &mut Messages, applied: &mut Vec<&'static str>) {
    for msg in msgs.iter_mut() {
        let mut hits = LiteTextFlags::default();

        mutate_message_text(msg, |text| {
            let flags = scan_lite_text_flags(text);
            if flags.is_clean() {
                return None;
            }

            let mut cur = Cow::Borrowed(text);
            let mut mutated_early = false;

            if flags.has(LiteTextFlags::UNICODE)
                && let Some(cleaned) = clean_text_unicode(&cur)
            {
                cur = Cow::Owned(cleaned);
                hits.set(LiteTextFlags::UNICODE);
                mutated_early = true;
            }

            if flags.has(LiteTextFlags::ANSI)
                && let Cow::Owned(stripped) = crate::text_search::strip_ansi_csi(&cur)
            {
                cur = Cow::Owned(stripped);
                hits.set(LiteTextFlags::ANSI);
                mutated_early = true;
            }

            if (flags.has(LiteTextFlags::WS) || mutated_early)
                && let Cow::Owned(normalized) = normalize_message_whitespace(&cur)
            {
                cur = Cow::Owned(normalized);
                hits.set(LiteTextFlags::WS);
            }

            if (flags.has(LiteTextFlags::SEP) || mutated_early)
                && let Some(collapsed) = try_collapse_separator_runs(&cur)
            {
                cur = Cow::Owned(collapsed);
                hits.set(LiteTextFlags::SEP);
            }

            if (flags.has(LiteTextFlags::JSON_HINT) || mutated_early)
                && let Some(minified) = try_compact_json_text(&cur)
            {
                cur = Cow::Owned(minified);
                hits.set(LiteTextFlags::JSON_HINT);
            }

            match cur {
                Cow::Borrowed(_) => None,
                Cow::Owned(s) => Some(s),
            }
        });

        for (bit, name) in LITE_TEXT_PASS_TAGS {
            if hits.has(bit) {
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
    if !has_consecutive_system_msgs(msgs) {
        return false;
    }
    let mut seen: Vec<(u64, usize)> = Vec::new();
    for (idx, msg) in msgs.iter().enumerate() {
        if msg.role != "system" {
            seen.clear();
        } else if let Some(h) = system_content_hash(msg) {
            if is_seen_system_dup(&seen, msgs, h, msg) {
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
