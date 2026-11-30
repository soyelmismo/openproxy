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

#[cfg(test)]
#[path = "../tests/unit/model_normalize.rs"]
mod tests;
