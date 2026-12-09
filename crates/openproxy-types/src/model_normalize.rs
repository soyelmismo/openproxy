//! Model ID normalization for matching against models.dev.
//!
//! Strips provider prefixes, free suffixes, date/version suffixes, and
//! normalizes known family naming variations (e.g. `gemini-2_5-pro` →
//! `gemini-2.5-pro`) so that `anthropic/claude-3-5-sonnet-20241022`
//! matches models.dev's `claude-3-5-sonnet`.

pub const MODEL_SUFFIXES: &[&str] = &[
    "-free-trial",
    "-free",
    ":free",
    "-low",
    "-high",
    "-medium",
    "-tiered",
    "-thinking",
    "-agent",
    "-preset",
    "-fast",
    "-turbo",
    ":thinking",
    ":online",
    ":extended",
    ":nitro",
];

/// Produces iterative candidate stripped forms of a model identifier by repeatedly
/// removing suffixes defined in `MODEL_SUFFIXES` without heap allocation.
pub fn candidate_normalized_forms(model: &str) -> impl Iterator<Item = &str> {
    let mut current = model;
    std::iter::from_fn(move || {
        let stripped = MODEL_SUFFIXES.iter().find_map(|s| {
            current
                .strip_suffix(s)
                .filter(|rem| !rem.is_empty() && *rem != current)
        })?;
        current = stripped;
        Some(stripped)
    })
}

fn strip_all_dynamic_suffixes(s: &str) -> &str {
    let mut cur = s;
    let strippers: [fn(&str) -> Option<&str>; 4] = [
        strip_date_suffix,
        strip_compact_yyyymmdd,
        strip_4digit_suffix,
        strip_version_suffix,
    ];
    for stripper in strippers {
        if let Some(stripped) = stripper(cur) {
            cur = stripped;
        }
    }
    cur
}

pub fn normalize_model_id(id: &str) -> String {
    let mut s: &str = id.rsplit_once('/').map_or(id, |(_, rest)| rest);
    for suffix in MODEL_SUFFIXES {
        s = s.trim_end_matches(suffix);
    }

    let replaced: std::borrow::Cow<'_, str> = if s.contains(':') {
        std::borrow::Cow::Owned(s.replace(':', "-"))
    } else {
        std::borrow::Cow::Borrowed(s)
    };

    let cur = strip_all_dynamic_suffixes(replaced.as_ref());
    normalize_family(cur).into_owned()
}

fn strip_fixed_suffix<'a, F>(s: &'a str, suffix_len: usize, predicate: F) -> Option<&'a str>
where
    F: FnOnce(&'a str) -> bool,
{
    if s.len() <= suffix_len {
        return None;
    }
    let idx = s.len() - suffix_len;
    if !s.is_char_boundary(idx) {
        return None;
    }
    if predicate(s.get(idx..).unwrap_or("")) {
        Some(s.get(..idx).unwrap_or(s))
    } else {
        None
    }
}

fn is_dash_date_suffix(suffix: &str) -> bool {
    let bytes = suffix.as_bytes();
    if bytes.len() != 11 {
        return false;
    }
    bytes[0] == b'-'
        && bytes[5] == b'-'
        && bytes[8] == b'-'
        && bytes[1..5]
            .iter()
            .chain(&bytes[6..8])
            .chain(&bytes[9..11])
            .all(u8::is_ascii_digit)
}

fn strip_date_suffix(s: &str) -> Option<&str> {
    strip_fixed_suffix(s, 11, is_dash_date_suffix)
}

fn strip_4digit_suffix(s: &str) -> Option<&str> {
    strip_fixed_suffix(s, 5, |suffix| {
        let bytes = suffix.as_bytes();
        bytes[0] == b'-' && bytes[1..5].iter().all(u8::is_ascii_digit)
    })
}

fn strip_version_suffix(s: &str) -> Option<&str> {
    let (prefix, rest) = s.rsplit_once("-v")?;
    if !rest.is_empty() && rest.as_bytes().iter().all(u8::is_ascii_digit) {
        Some(prefix)
    } else {
        None
    }
}

fn strip_compact_yyyymmdd(s: &str) -> Option<&str> {
    strip_fixed_suffix(s, 9, |suffix| {
        if !suffix.starts_with('-') {
            return false;
        }
        let digits = &suffix[1..];
        if digits.len() != 8 || !digits.as_bytes().iter().all(u8::is_ascii_digit) {
            return false;
        }
        let year = digits.get(..4).unwrap_or(digits);
        year.starts_with("19") || year.starts_with("20")
    })
}

fn normalize_family(s: &str) -> std::borrow::Cow<'_, str> {
    if s.starts_with("gemini-") && s.contains('_') {
        std::borrow::Cow::Owned(s.replace('_', "."))
    } else {
        std::borrow::Cow::Borrowed(s)
    }
}

fn parse_ascii_u16(bytes: &[u8]) -> Option<u16> {
    if bytes.is_empty() {
        return None;
    }
    let mut acc: u16 = 0;
    for &b in bytes {
        if !b.is_ascii_digit() {
            return None;
        }
        acc = acc.checked_mul(10)?.checked_add(u16::from(b - b'0'))?;
    }
    Some(acc)
}

fn strip_valid_dash_date(s: &str) -> Option<&str> {
    strip_fixed_suffix(s, 11, |suffix| {
        let b = suffix.as_bytes();
        if b.len() != 11 || b[0] != b'-' || b[5] != b'-' || b[8] != b'-' {
            return false;
        }
        let (Some(year), Some(month), Some(day)) = (
            parse_ascii_u16(&b[1..5]),
            parse_ascii_u16(&b[6..8]),
            parse_ascii_u16(&b[9..11]),
        ) else {
            return false;
        };
        (1900..=2099).contains(&year) && (1..=12).contains(&month) && (1..=31).contains(&day)
    })
}

fn strip_valid_yyyymmdd(s: &str) -> Option<&str> {
    strip_fixed_suffix(s, 9, |suffix| {
        let b = suffix.as_bytes();
        if b.len() != 9 || b[0] != b'-' {
            return false;
        }
        let (Some(year), Some(month), Some(day)) = (
            parse_ascii_u16(&b[1..5]),
            parse_ascii_u16(&b[5..7]),
            parse_ascii_u16(&b[7..9]),
        ) else {
            return false;
        };
        (1900..=2099).contains(&year) && (1..=12).contains(&month) && (1..=31).contains(&day)
    })
}

fn strip_valid_yyyymm(s: &str) -> Option<&str> {
    strip_fixed_suffix(s, 7, |suffix| {
        let b = suffix.as_bytes();
        if b.len() != 7 || b[0] != b'-' {
            return false;
        }
        let (Some(year), Some(month)) = (parse_ascii_u16(&b[1..5]), parse_ascii_u16(&b[5..7]))
        else {
            return false;
        };
        (1900..=2099).contains(&year) && (1..=12).contains(&month)
    })
}

fn strip_valid_4digit_snapshot(s: &str) -> Option<&str> {
    strip_fixed_suffix(s, 5, |suffix| {
        let b = suffix.as_bytes();
        if b.len() != 5 || b[0] != b'-' {
            return false;
        }
        let (Some(first), Some(second)) = (parse_ascii_u16(&b[1..3]), parse_ascii_u16(&b[3..5]))
        else {
            return false;
        };
        let is_mmdd = (1..=12).contains(&first) && (1..=31).contains(&second);
        let is_yymm = (20..=39).contains(&first) && (1..=12).contains(&second);
        is_mmdd || is_yymm
    })
}

fn strip_valid_3digit_revision(s: &str) -> Option<&str> {
    strip_fixed_suffix(s, 4, |suffix| {
        let b = suffix.as_bytes();
        if b.len() != 4 || b[0] != b'-' || b[1] != b'0' {
            return false;
        }
        parse_ascii_u16(&b[1..4]).is_some_and(|rev| (1..=99).contains(&rev))
    })
}

fn strip_snapshot_suffix(s: &str) -> &str {
    strip_valid_dash_date(s)
        .or_else(|| strip_valid_yyyymmdd(s))
        .or_else(|| strip_valid_yyyymm(s))
        .or_else(|| strip_valid_4digit_snapshot(s))
        .or_else(|| strip_valid_3digit_revision(s))
        .or_else(|| s.strip_suffix("-latest").filter(|rem| !rem.is_empty()))
        .unwrap_or(s)
}

fn is_combo_alias(s: &str) -> bool {
    s.get(..6)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("combo:"))
}

fn normalize_target_model_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if is_combo_alias(trimmed) {
        return None;
    }
    let after_slash = trimmed.rsplit_once('/').map_or(trimmed, |(_, rest)| rest);
    if after_slash.is_empty() || is_combo_alias(after_slash) {
        return None;
    }
    let mut lower = after_slash.to_ascii_lowercase();
    let stripped_len = strip_snapshot_suffix(&lower).len();
    lower.truncate(stripped_len);
    (!lower.is_empty()).then_some(lower)
}

/// Strict equality check between an upstream-reported `model` identifier and
/// the resolved `target.model` identifier.
///
/// This helper is **EXCLUSIVELY** for validating the `model` field returned by
/// an upstream provider against the resolved `target.model` (never against a
/// `combo:*` alias).
///
/// Normalization trims surrounding whitespace, lowercases ASCII characters,
/// removes any vendor prefix up to and including the last `/`, and strips a
/// single trailing snapshot suffix (`-YYYY-MM-DD`, `-YYYYMMDD`, `-YYYYMM`,
/// `-MMDD`, `-NNN`, or `-latest`). Both normalized forms must be non-empty and
/// match exactly.
#[must_use]
pub fn model_id_matches_target(reported: &str, expected: &str) -> bool {
    let (Some(norm_reported), Some(norm_expected)) = (
        normalize_target_model_id(reported),
        normalize_target_model_id(expected),
    ) else {
        return false;
    };
    norm_reported == norm_expected
}

#[cfg(test)]
#[path = "../tests/unit/model_normalize.rs"]
mod tests;
