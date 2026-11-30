//! Network, contact, and financial candidate extraction (Email, IP, CreditCard, Phone).

use openproxy_types::config::PiiEntity;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::ops::Range;
use std::str::FromStr;

use super::super::protected::is_in_protected_range;
use super::super::regexes::{
    REGEX_CREDIT_CARD_CANDIDATE, REGEX_DATE_OR_TIME, REGEX_EMAIL, REGEX_IBAN_CANDIDATE, REGEX_IPV4,
    REGEX_IPV6, REGEX_PHONE_INTL, REGEX_PHONE_REGIONAL,
};
use super::super::validators::{is_valid_iban, luhn_check};
use super::Candidate;

/// ASCII identifier bytes. A real IPv6 address never has one glued to the
/// `::` it starts or ends with; code paths always do.
#[inline]
fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

#[inline]
fn normalize_decimal_digit(c: char) -> Option<char> {
    if c.is_ascii_digit() {
        Some(c)
    } else if ('\u{FF10}'..='\u{FF19}').contains(&c) {
        char::from_u32(u32::from(b'0') + (c as u32 - 0xFF10))
    } else {
        c.to_digit(10).and_then(|d| char::from_digit(d, 10))
    }
}

pub(crate) fn collect_network_finance_candidates<'a>(
    entities: &[PiiEntity],
    text: &'a str,
    syntax_protected: &[Range<usize>],
    candidates: &mut Vec<Candidate<'a>>,
) {
    if entities.contains(&PiiEntity::Email) && (text.contains('@') || !text.is_ascii()) {
        for m in REGEX_EMAIL.find_iter(text) {
            let s = m.as_str();
            // URL-encoded npm scopes (`@scope%2Fpackage@1.2.3.patch`) and
            // paths are not addresses: no real local part carries
            // percent-encoding or slashes. Masking them also strands a
            // placeholder behind an `@`, which the restore stage then refuses
            // to detach from the contact boundary.
            if s.contains('%') || s.contains('/') {
                continue;
            }
            if !is_in_protected_range(syntax_protected, m.start(), m.end()) {
                candidates.push(Candidate {
                    start: m.start(),
                    end: m.end(),
                    entity: PiiEntity::Email,
                    matched_text: m.as_str(),
                });
            }
        }
    }

    if entities.contains(&PiiEntity::CreditCard) {
        for m in REGEX_CREDIT_CARD_CANDIDATE.find_iter(text) {
            // Preceded by another hyphenated or spaced digit run.
            if m.start() > 0 {
                let head = &text[..m.start()];
                if head.ends_with('-') || head.ends_with(' ') {
                    let trimmed = head.trim_end_matches(['-', ' ']);
                    if trimmed.ends_with(|c: char| c.is_ascii_digit()) {
                        continue;
                    }
                }
            }
            // Followed by another digit run: 20+ digit product keys and
            // serials such as 4532-0151-1283-0366-1234.
            if m.end() < text.len() {
                let tail = &text[m.end()..];
                if tail.starts_with('-') || tail.starts_with(' ') {
                    let trimmed = tail.trim_start_matches(['-', ' ']);
                    if trimmed.starts_with(|c: char| c.is_ascii_digit()) {
                        continue;
                    }
                }
            }
            let s = m.as_str();
            let digits: String = s.chars().filter_map(normalize_decimal_digit).collect();
            if luhn_check(&digits) && !is_in_protected_range(syntax_protected, m.start(), m.end()) {
                candidates.push(Candidate {
                    start: m.start(),
                    end: m.end(),
                    entity: PiiEntity::CreditCard,
                    matched_text: s,
                });
            }
        }
        if text.len() >= 15 {
            for m in REGEX_IBAN_CANDIDATE.find_iter(text) {
                let s = m.as_str();
                if is_valid_iban(s) && !is_in_protected_range(syntax_protected, m.start(), m.end())
                {
                    candidates.push(Candidate {
                        start: m.start(),
                        end: m.end(),
                        entity: PiiEntity::CreditCard,
                        matched_text: s,
                    });
                }
            }
        }
    }

    if entities.contains(&PiiEntity::Ip) {
        if text.contains('.') {
            for m in REGEX_IPV4.find_iter(text) {
                let s = m.as_str();
                let is_semver = m.start() > 0
                    && (text.as_bytes()[m.start() - 1] == b'v'
                        || text.as_bytes()[m.start() - 1] == b'V');
                if is_semver {
                    continue;
                }
                if m.start() > 1
                    && text.as_bytes()[m.start() - 1] == b'.'
                    && text.as_bytes()[m.start() - 2].is_ascii_digit()
                {
                    continue;
                }
                if m.end() + 1 < text.len()
                    && text.as_bytes()[m.end()] == b'.'
                    && text.as_bytes()[m.end() + 1].is_ascii_digit()
                {
                    continue;
                }

                if Ipv4Addr::from_str(s).is_ok()
                    && !is_in_protected_range(syntax_protected, m.start(), m.end())
                {
                    candidates.push(Candidate {
                        start: m.start(),
                        end: m.end(),
                        entity: PiiEntity::Ip,
                        matched_text: s,
                    });
                }
            }
        }

        if text.contains(':') {
            for m in REGEX_IPV6.find_iter(text) {
                if m.start() > 0 {
                    let prev = text.as_bytes()[m.start() - 1];
                    if prev == b':' || prev.is_ascii_hexdigit() {
                        continue;
                    }
                }
                if m.end() < text.len() {
                    let next = text.as_bytes()[m.end()];
                    if next == b':' || next.is_ascii_hexdigit() {
                        continue;
                    }
                }
                let s = m.as_str();
                // Rust, C++ and Python path separators are not compressed
                // addresses: `db::skills_store` and `openproxy-adapters::eac`
                // start or end with `::` glued to an identifier, which no real
                // address does. Matching them corrupts the payload with an IPv6
                // placeholder the restore stage cannot detach from its token.
                if s.starts_with("::")
                    && m.start() > 0
                    && is_ident_byte(text.as_bytes()[m.start() - 1])
                {
                    continue;
                }
                if s.ends_with("::")
                    && m.end() < text.len()
                    && is_ident_byte(text.as_bytes()[m.end()])
                {
                    continue;
                }
                if s == "::" {
                    let attached = text[..m.start()]
                        .chars()
                        .next_back()
                        .is_some_and(|c| c.is_alphanumeric() || c == '_')
                        || text[m.end()..]
                            .chars()
                            .next()
                            .is_some_and(|c| c.is_alphanumeric() || c == '_');
                    let previous_word = text[..m.start()]
                        .trim_end_matches(|c: char| c.is_whitespace() || c == ':' || c == '=')
                        .rsplit(|c: char| !c.is_alphanumeric() && c != '_')
                        .next()
                        .unwrap_or("");
                    let network_context = [
                        "ip",
                        "ipv6",
                        "host",
                        "address",
                        "bind",
                        "listen",
                        "listening",
                        "interface",
                        "gateway",
                        "ip_address",
                        "bind_address",
                    ]
                    .iter()
                    .any(|label| previous_word.eq_ignore_ascii_case(label));
                    if attached || (text.trim() != "::" && !network_context) {
                        continue;
                    }
                }
                if s.contains(':')
                    && Ipv6Addr::from_str(s).is_ok()
                    && !is_in_protected_range(syntax_protected, m.start(), m.end())
                {
                    candidates.push(Candidate {
                        start: m.start(),
                        end: m.end(),
                        entity: PiiEntity::Ip,
                        matched_text: s,
                    });
                }
            }
        }
    }

    if entities.contains(&PiiEntity::Phone) {
        if text.contains('+') || !text.is_ascii() {
            for m in REGEX_PHONE_INTL.find_iter(text) {
                if m.start() > 0 && text.as_bytes()[m.start() - 1].is_ascii_alphanumeric() {
                    continue;
                }
                if m.end() < text.len() && text.as_bytes()[m.end()].is_ascii_digit() {
                    continue;
                }
                if m.end() < text.len() {
                    let tail = &text[m.end()..];
                    if tail.starts_with('-') || tail.starts_with('.') || tail.starts_with(' ') {
                        let trimmed = tail.trim_start_matches(['-', '.', ' ']);
                        if trimmed.starts_with(|c: char| c.is_ascii_digit()) {
                            continue;
                        }
                    }
                }

                let s = m.as_str();
                let digit_count = s
                    .chars()
                    .filter(|&c| normalize_decimal_digit(c).is_some())
                    .count();
                if (7..=15).contains(&digit_count)
                    && !REGEX_DATE_OR_TIME.is_match(s)
                    && !is_in_protected_range(syntax_protected, m.start(), m.end())
                {
                    candidates.push(Candidate {
                        start: m.start(),
                        end: m.end(),
                        entity: PiiEntity::Phone,
                        matched_text: s,
                    });
                }
            }
        }

        for m in REGEX_PHONE_REGIONAL.find_iter(text) {
            if m.start() > 0 {
                let prev = text.as_bytes()[m.start() - 1];
                if prev.is_ascii_alphanumeric() || matches!(prev, b'+' | b'*' | b'/' | b'=' | b'%')
                {
                    continue;
                }
                let head = &text[..m.start()];
                if head.ends_with('-') || head.ends_with('.') || head.ends_with(' ') {
                    let trimmed = head.trim_end_matches(['-', '.', ' ']);
                    if trimmed.ends_with(|c: char| c.is_ascii_digit()) {
                        continue;
                    }
                }
            }
            if m.end() < text.len() {
                let tail = &text[m.end()..];
                if tail.starts_with('-') || tail.starts_with('.') || tail.starts_with(' ') {
                    let trimmed = tail.trim_start_matches(['-', '.', ' ']);
                    if trimmed.starts_with(|c: char| c.is_ascii_digit()) {
                        continue;
                    }
                }
            }

            let s = m.as_str();
            let digit_count = s
                .chars()
                .filter(|&c| normalize_decimal_digit(c).is_some())
                .count();
            if (7..=15).contains(&digit_count)
                && !REGEX_DATE_OR_TIME.is_match(s)
                && !is_in_protected_range(syntax_protected, m.start(), m.end())
            {
                candidates.push(Candidate {
                    start: m.start(),
                    end: m.end(),
                    entity: PiiEntity::Phone,
                    matched_text: s,
                });
            }
        }
    }
}
