use std::borrow::Cow;

thread_local! {
    static ANSI_BUF: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn skip_csi_sequence(bytes: &[u8], mut i: usize) -> usize {
    i += 2;
    while i < bytes.len() && !(0x40..=0x7E).contains(&bytes[i]) {
        i += 1;
    }
    if i < bytes.len() {
        i += 1;
    }
    i
}

/// Strip ANSI CSI escape sequences from `text`.
///
/// CSI grammar: ESC `[` [param bytes 0x30-0x3F] [intermediate bytes 0x20-0x2F]
/// [final byte 0x40-0x7E], covering SGR color codes, cursor movement and erase.
/// Uses `memchr` to locate ESC (0x1B) and returns `Cow::Borrowed` when absent.
pub(crate) fn strip_ansi_csi(text: &str) -> Cow<'_, str> {
    let bytes = text.as_bytes();
    let Some(first_esc) = memchr::memchr(0x1B, bytes) else {
        return Cow::Borrowed(text);
    };

    ANSI_BUF.with_borrow_mut(|out| {
        out.clear();
        out.reserve(bytes.len());
        if first_esc > 0 {
            out.extend_from_slice(&bytes[..first_esc]);
        }
        let mut i = first_esc;
        while i < bytes.len() {
            let Some(rel) = memchr::memchr(0x1B, &bytes[i..]) else {
                out.extend_from_slice(&bytes[i..]);
                break;
            };
            if rel > 0 {
                out.extend_from_slice(&bytes[i..i + rel]);
                i += rel;
            }
            if i + 1 < bytes.len() && bytes[i + 1] == b'[' {
                i = skip_csi_sequence(bytes, i);
            } else {
                i += 1;
            }
        }
        let s = std::str::from_utf8(out).unwrap_or_default();
        Cow::Owned(s.to_string())
    })
}

pub(crate) fn contains_case_insensitive_ascii(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return true;
    }
    if haystack.len() < needle.len() {
        return false;
    }
    let haystack_bytes = haystack.as_bytes();
    let needle_bytes = needle.as_bytes();
    let first_lo = needle_bytes[0].to_ascii_lowercase();
    let first_hi = needle_bytes[0].to_ascii_uppercase();
    let limit = haystack_bytes.len() - needle_bytes.len();
    let mut pos = 0;

    while pos <= limit {
        let Some(offset) = (if first_lo == first_hi {
            memchr::memchr(first_lo, &haystack_bytes[pos..=limit])
        } else {
            memchr::memchr2(first_lo, first_hi, &haystack_bytes[pos..=limit])
        }) else {
            return false;
        };
        let idx = pos + offset;
        if haystack_bytes[idx..idx + needle_bytes.len()].eq_ignore_ascii_case(needle_bytes) {
            return true;
        }
        pos = idx + 1;
    }
    false
}

pub(crate) fn is_valid_json_document(text: &str) -> bool {
    let trimmed = text.trim();
    let has_delims = (trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('[') && trimmed.ends_with(']'));
    has_delims && serde_json::from_str::<&serde_json::value::RawValue>(trimmed).is_ok()
}

pub(crate) fn opening_fence(line: &str) -> Option<char> {
    let trimmed = line.trim_start_matches([' ', '\t']);
    if trimmed.starts_with("```") {
        Some('`')
    } else if trimmed.starts_with("~~~") {
        Some('~')
    } else {
        None
    }
}

pub(crate) fn is_closing_fence(line: &str, fence: char) -> bool {
    let trimmed = line.trim();
    let count = trimmed.chars().take_while(|&c| c == fence).count();
    count >= 3 && count == trimmed.len()
}

#[cfg(test)]
#[path = "../tests/unit/text_search.rs"]
mod tests;
