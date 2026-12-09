//! Streaming window replacer and SSE chunk restoration stage.

use aho_corasick::{AhoCorasick, AhoCorasickKind, MatchKind};
use std::collections::HashMap;

mod contact;
use contact::{contact_kind, extends_contact_left, extends_contact_right};

#[inline]
fn is_token_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Placeholders the redactor minted itself (`{prefix}` + 8 lowercase hex, per
/// `get_or_create_placeholder`'s SECRET_PREFIX_MAP, plus the attached CLI
/// alias `-p` + placeholder) are unique fixed-width strings that cannot occur
/// in natural text by accident. For them the token boundaries that protect
/// human-authored placeholders must be skipped: the forward pass can leave
/// them glued to identifiers (`step-5-psec_x` inside a model slug,
/// `sec_x_receipts` as a table name), and a boundary check would make those
/// originals permanently unrestorable.
#[inline]
fn is_synthetic_secret_placeholder(pat: &str) -> bool {
    let body = pat.strip_prefix("-p").unwrap_or(pat);
    for prefix in [
        "sec_",
        "sk-proj-",
        "sk-",
        "op_live_",
        "op_test_",
        "mcp_live_",
        "mcp_test_",
        "ghp_",
        "gho_",
        "xoxb_",
        "Bearer sec_",
    ] {
        if let Some(hex) = body.strip_prefix(prefix)
            && hex.len() == 8
            && hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return true;
        }
    }
    false
}

fn json_escape_string(s: &str) -> String {
    let Ok(json) = serde_json::to_string(s) else {
        return s.to_string();
    };
    if json.starts_with('"') && json.ends_with('"') && json.len() >= 2 {
        json[1..json.len() - 1].to_string()
    } else {
        json
    }
}

#[derive(Debug)]
struct ReplacerDictionary {
    automaton: Option<AhoCorasick>,
    patterns: Vec<String>,
    replacements: Vec<String>,
    first_byte_mask: [u64; 256],
    prefix_first_bytes: [bool; 256],
    max_len: usize,
}

impl Drop for ReplacerDictionary {
    fn drop(&mut self) {
        use zeroize::Zeroize;
        for pat in &mut self.patterns {
            pat.zeroize();
        }
        self.patterns.clear();
        for rep in &mut self.replacements {
            rep.zeroize();
        }
        self.replacements.clear();
    }
}

#[derive(Clone, Copy)]
struct DictMatch {
    pat_idx: usize,
    start: usize,
    end: usize,
}

enum DictMatchIter<'a> {
    Bitmask {
        dict: &'a ReplacerDictionary,
        input: &'a [u8],
        pos: usize,
    },
    Automaton(aho_corasick::FindIter<'a, 'a>),
}

impl Iterator for DictMatchIter<'_> {
    type Item = DictMatch;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        match self {
            DictMatchIter::Bitmask { dict, input, pos } => {
                let len = input.len();
                let mut cur = *pos;
                while cur < len {
                    let mut mask = dict.first_byte_mask[input[cur] as usize];
                    while mask != 0 {
                        let pat_idx = mask.trailing_zeros() as usize;
                        mask &= mask - 1;
                        let pat_bytes = dict.patterns[pat_idx].as_bytes();
                        let end = cur + pat_bytes.len();
                        if end <= len && input[cur..end].eq_ignore_ascii_case(pat_bytes) {
                            *pos = end.max(cur + 1);
                            return Some(DictMatch {
                                pat_idx,
                                start: cur,
                                end,
                            });
                        }
                    }
                    cur += 1;
                }
                *pos = len;
                None
            }
            DictMatchIter::Automaton(iter) => iter.next().map(|m| DictMatch {
                pat_idx: m.pattern().as_usize(),
                start: m.start(),
                end: m.end(),
            }),
        }
    }
}

impl ReplacerDictionary {
    #[inline]
    fn find_iter<'a>(&'a self, input: &'a str) -> DictMatchIter<'a> {
        if let Some(ref ac) = self.automaton {
            DictMatchIter::Automaton(ac.find_iter(input))
        } else {
            DictMatchIter::Bitmask {
                dict: self,
                input: input.as_bytes(),
                pos: 0,
            }
        }
    }

    #[inline]
    fn has_prefix_ignore_ascii_case(&self, s: &str) -> bool {
        let s_len = s.len();
        if s_len == 0 || s_len >= self.max_len {
            return false;
        }
        let s_bytes = s.as_bytes();
        if !self.prefix_first_bytes[s_bytes[0].to_ascii_lowercase() as usize] {
            return false;
        }
        for pat in &self.patterns {
            if pat.len() <= s_len {
                break;
            }
            if pat.as_bytes()[..s_len].eq_ignore_ascii_case(s_bytes) {
                return true;
            }
        }
        false
    }
}

/// Placeholders split across SSE chunk boundaries (chunk 1 has `alex.turn`,
/// chunk 2 has `er1@fastmail.com`) are buffered until the match is decidable,
/// so restoration stays O(N) through one Aho-Corasick automaton.
#[derive(Debug, Clone)]
pub struct StreamingWindowReplacer {
    dict: Option<std::sync::Arc<ReplacerDictionary>>,
    pending: String,
    last_char: Option<char>,
}

impl StreamingWindowReplacer {
    pub fn new(mapping: HashMap<String, String>) -> Self {
        if mapping.is_empty() {
            return Self {
                dict: None,
                pending: String::new(),
                last_char: None,
            };
        }

        let mut pairs: Vec<(String, String)> = mapping.into_iter().collect();
        pairs.sort_by(|(k1, v1), (k2, v2)| {
            k2.len()
                .cmp(&k1.len())
                .then_with(|| k1.cmp(k2))
                .then_with(|| v1.cmp(v2))
        });

        let max_len = pairs.first().map_or(0, |(k, _)| k.len());
        let mut patterns = Vec::with_capacity(pairs.len());
        let mut replacements = Vec::with_capacity(pairs.len());
        let mut first_byte_mask = [0u64; 256];
        let mut prefix_first_bytes = [false; 256];
        for (idx, (k, v)) in pairs.into_iter().enumerate() {
            if let Some(&first_byte) = k.as_bytes().first() {
                let lower = first_byte.to_ascii_lowercase() as usize;
                let upper = first_byte.to_ascii_uppercase() as usize;
                if k.len() > 1 {
                    prefix_first_bytes[lower] = true;
                }
                if idx < 64 {
                    first_byte_mask[lower] |= 1u64 << idx;
                    first_byte_mask[upper] |= 1u64 << idx;
                }
            }
            patterns.push(k);
            replacements.push(v);
        }

        let automaton = if patterns.len() > 64 {
            AhoCorasick::builder()
                .ascii_case_insensitive(true)
                .match_kind(MatchKind::LeftmostLongest)
                .kind(Some(AhoCorasickKind::ContiguousNFA))
                .build(&patterns)
                .ok()
        } else {
            None
        };

        Self {
            dict: Some(std::sync::Arc::new(ReplacerDictionary {
                automaton,
                patterns,
                replacements,
                first_byte_mask,
                prefix_first_bytes,
                max_len,
            })),
            pending: String::new(),
            last_char: None,
        }
    }

    pub fn from_session(session: &super::session::PiiSession) -> Self {
        if session.reversible {
            Self::new(session.restoration_mapping())
        } else {
            Self::new(HashMap::new())
        }
    }

    pub fn is_empty(&self) -> bool {
        self.dict.is_none()
    }

    pub fn process(&mut self, chunk: &str) -> String {
        self.process_internal(chunk, false)
    }

    pub fn flush(&mut self) -> String {
        if self.pending.is_empty() {
            return String::new();
        }
        let mut pending = std::mem::take(&mut self.pending);
        let out = self.process_internal(&pending, true);
        openproxy_types::zdr::zeroize_string(&mut pending);
        self.last_char = None;
        out
    }

    fn process_internal(&mut self, chunk: &str, is_eof: bool) -> String {
        let Some(ref dict) = self.dict else {
            return chunk.to_string();
        };
        if dict.patterns.is_empty() {
            return chunk.to_string();
        }

        let input: std::borrow::Cow<'_, str> = if self.pending.is_empty() {
            if chunk.is_empty() {
                return String::new();
            }
            std::borrow::Cow::Borrowed(chunk)
        } else {
            let mut s = std::mem::take(&mut self.pending);
            s.push_str(chunk);
            std::borrow::Cow::Owned(s)
        };

        if input.is_empty() {
            return String::new();
        }

        let len = input.len();
        let undecidable_start = if is_eof {
            None
        } else {
            let mut start = len.saturating_sub(dict.max_len.saturating_sub(1));
            while !input.is_char_boundary(start) {
                start += 1;
            }
            input[start..].char_indices().find_map(|(offset, _)| {
                let pos = start + offset;
                dict.has_prefix_ignore_ascii_case(&input[pos..])
                    .then_some(pos)
            })
        };
        let mut out = String::with_capacity(len + 32);
        let mut last_end = 0;

        for mat in dict.find_iter(input.as_ref()) {
            // A complete short alias can still be the beginning of a longer
            // placeholder: `Alex ` + `Vance`. Do not emit the first-name alias
            // before the full-name match can be decided on the next chunk.
            if undecidable_start.is_some_and(|start| mat.start >= start) {
                break;
            }
            if mat.start < last_end {
                continue;
            }

            let pat_idx = mat.pat_idx;
            let pat = &dict.patterns[pat_idx];

            let mat_start = mat.start;
            let mat_end = mat.end;

            // 1. Check LEFT boundary
            let prev_char = if mat_start > 0 {
                input[..mat_start].chars().next_back()
            } else {
                self.last_char
            };

            let synthetic = is_synthetic_secret_placeholder(pat);
            let pat_starts_token =
                pat.starts_with(is_token_char) || pat.starts_with('+') || pat.starts_with("-p");
            if !synthetic && pat_starts_token && prev_char.is_some_and(is_token_char) {
                continue;
            }
            let contact = contact_kind(pat);
            if contact.is_some_and(|kind| prev_char.is_some_and(|c| extends_contact_left(kind, c)))
            {
                continue;
            }

            // 2. Check RIGHT boundary
            if mat_end == len {
                if !is_eof {
                    let candidate = &input[mat_start..];
                    let is_prefix = dict.has_prefix_ignore_ascii_case(candidate);
                    let pat_ends_token = pat.ends_with(is_token_char);
                    if is_prefix || pat_ends_token {
                        out.push_str(&input[last_end..mat_start]);
                        self.last_char = input[..mat_start].chars().next_back().or(self.last_char);
                        self.pending = candidate.to_string();
                        return out;
                    }
                }
            } else {
                let next_char = input[mat_end..].chars().next();
                let pat_ends_token = pat.ends_with(is_token_char);
                if !synthetic && pat_ends_token && next_char.is_some_and(is_token_char) {
                    continue;
                }
                if let Some(kind) = contact {
                    match extends_contact_right(kind, &input[mat_end..], is_eof) {
                        Some(true) => continue,
                        Some(false) => {}
                        None => {
                            out.push_str(&input[last_end..mat_start]);
                            self.last_char =
                                input[..mat_start].chars().next_back().or(self.last_char);
                            self.pending = input[mat_start..].to_string();
                            return out;
                        }
                    }
                }
            }

            out.push_str(&input[last_end..mat_start]);
            out.push_str(&dict.replacements[pat_idx]);
            last_end = mat_end;
            if let Some(c) = out.chars().next_back() {
                self.last_char = Some(c);
            }
        }

        let trailing = &input[last_end..];
        if trailing.is_empty() {
            if let Some(c) = out.chars().next_back() {
                self.last_char = Some(c);
            }
            return out;
        }

        if is_eof || dict.max_len == 0 {
            out.push_str(trailing);
            if let Some(c) = out.chars().next_back() {
                self.last_char = Some(c);
            }
            return out;
        }

        // Avoid O(N^2): limit scan to the last max_len bytes
        let scan_start = if trailing.len() >= dict.max_len {
            let mut idx = trailing.len() - (dict.max_len - 1);
            while idx < trailing.len() && !trailing.is_char_boundary(idx) {
                idx += 1;
            }
            idx.min(trailing.len())
        } else {
            0
        };

        out.push_str(&trailing[..scan_start]);

        let mut split_point = None;
        for (offset, _) in trailing[scan_start..].char_indices() {
            let abs_offset = scan_start + offset;
            let suffix = &trailing[abs_offset..];
            if dict.has_prefix_ignore_ascii_case(suffix) {
                split_point = Some(abs_offset);
                break;
            }
        }

        if let Some(offset) = split_point {
            out.push_str(&trailing[scan_start..offset]);
            self.pending = trailing[offset..].to_string();
        } else {
            out.push_str(&trailing[scan_start..]);
        }

        let emitted_end = input.len() - self.pending.len();
        self.last_char = input[..emitted_end].chars().next_back().or(self.last_char);

        out
    }
}

impl Drop for StreamingWindowReplacer {
    fn drop(&mut self) {
        openproxy_types::zdr::zeroize_string(&mut self.pending);
    }
}

mod stage;
pub use stage::PiiRestorationStage;
