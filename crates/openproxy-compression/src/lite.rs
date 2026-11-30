use crate::visitor::mutate_message_text;
use openproxy_types::OpenAIMessage;
/// 5 técnicas deterministas de compresión ligera (zero semantic change).
///
/// Cada técnica opera sobre `Vec<OpenAIMessage>` y reporta si aplicó cambios.
use std::borrow::Cow;

type Messages = Vec<OpenAIMessage>;

// Technique 1: Collapse whitespace

fn collapse_msg_whitespace(msg: &mut OpenAIMessage) -> bool {
    mutate_message_text(msg, |text| match normalize_message_whitespace(text) {
        Cow::Borrowed(_) => None,
        Cow::Owned(normalized) => Some(normalized),
    })
}

pub fn collapse_whitespace(msgs: &mut Messages) -> Vec<&'static str> {
    let mut applied = Vec::new();
    for msg in msgs.iter_mut() {
        if collapse_msg_whitespace(msg) {
            applied.push("lite::collapse_whitespace");
        }
    }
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

pub fn dedup_system_prompt(msgs: &mut Messages) -> Vec<&'static str> {
    if msgs.iter().filter(|m| m.role == "system").count() <= 1 {
        return Vec::new();
    }
    let mut applied = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    msgs.retain(|msg| {
        if msg.role != "system" {
            seen.clear();
            return true;
        }
        let key = match msg.content.as_ref() {
            Some(serde_json::Value::String(s)) if !s.is_empty() => Some(s.clone()),
            Some(v) if !v.is_null() => serde_json::to_string(v)
                .ok()
                .filter(|s| !s.is_empty() && s != "[]"),
            _ => None,
        };
        let Some(key) = key else {
            return true;
        };
        if !seen.insert(key) {
            applied.push("lite::dedup_system_prompt");
            return false;
        }
        true
    });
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

pub fn remove_redundant_content(msgs: &mut Messages) -> Vec<&'static str> {
    let mut applied = Vec::new();
    if msgs.len() <= 1 {
        return applied;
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

pub fn clean_invisible_unicode(msgs: &mut Messages) -> Vec<&'static str> {
    let mut applied = Vec::new();
    for msg in msgs.iter_mut() {
        if mutate_message_text(msg, clean_text_unicode) {
            applied.push("lite::clean_unicode");
        }
    }
    applied
}

// Technique 7: Strip ANSI escape sequences

pub fn strip_ansi_escapes(msgs: &mut Messages) -> Vec<&'static str> {
    let mut applied = Vec::new();
    for msg in msgs.iter_mut() {
        if mutate_message_text(msg, |text| match crate::text_search::strip_ansi_csi(text) {
            Cow::Borrowed(_) => None,
            Cow::Owned(stripped) => Some(stripped),
        }) {
            applied.push("lite::strip_ansi");
        }
    }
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
    if minified.len() < text.len()
        && serde_json::from_str::<&serde_json::value::RawValue>(&minified).is_ok()
    {
        Some(minified)
    } else {
        None
    }
}

pub fn compact_json(msgs: &mut Messages) -> Vec<&'static str> {
    let mut applied = Vec::new();
    for msg in msgs.iter_mut() {
        if mutate_message_text(msg, try_compact_json_text) {
            applied.push("lite::compact_json");
        }
    }
    applied
}

// Technique 9: Collapse decorative ASCII separators

pub fn collapse_ascii_separators(msgs: &mut Messages) -> Vec<&'static str> {
    let mut applied = Vec::new();
    for msg in msgs.iter_mut() {
        if mutate_message_text(msg, try_collapse_separator_runs) {
            applied.push("lite::collapse_separators");
        }
    }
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

fn is_valid_json_document(text: &str) -> bool {
    let trimmed = text.trim();
    let has_delims = (trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']'));
    has_delims && serde_json::from_str::<&serde_json::value::RawValue>(trimmed).is_ok()
}

fn opening_fence(line: &str) -> Option<char> {
    let trimmed = line.trim_start_matches([' ', '\t']);
    if trimmed.starts_with("```") {
        Some('`')
    } else if trimmed.starts_with("~~~") {
        Some('~')
    } else {
        None
    }
}

fn is_closing_fence(line: &str, fence: char) -> bool {
    let trimmed = line.trim();
    let count = trimmed.chars().take_while(|&c| c == fence).count();
    count >= 3 && count == trimmed.len()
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
pub fn apply_lite(msgs: &mut Messages) -> Vec<&'static str> {
    let mut all: Vec<&'static str> = Vec::new();
    all.extend(clean_invisible_unicode(msgs));
    all.extend(strip_ansi_escapes(msgs));
    all.extend(collapse_whitespace(msgs));
    all.extend(collapse_ascii_separators(msgs));
    all.extend(compact_json(msgs));
    all.extend(dedup_system_prompt(msgs));
    all.extend(remove_redundant_content(msgs));
    all
}

#[cfg(test)]
#[path = "lite_tests.rs"]
mod tests;
