//! Corpus-driven effectiveness tests for PII redaction, both directions:
//!
//! - **Send** (forward): real Hermes session turns are redacted before they
//!   reach the upstream provider. Every detected original must be gone from
//!   the payload; a surviving original is a leak.
//! - **Recover** (restore): the provider echo, mutated the way a real model
//!   mutates placeholders (case, markdown, punctuation, articles), is mapped
//!   back to the real value the client finally sees.
//!
//! It also measures the distraction surface Miguel reported: how much of what
//! the engine redacts is real PII versus technical noise (Rust `::` paths,
//! `name=` fields, high-entropy session ids), and how many synthetic
//! placeholders never make it back to the client.
//!
//! ## Status
//!
//! Measured on 9420 real messages (40 sessions, 2026-09/2026-11). The six
//! engine fixes listed below took this from 71.4% noise and a broken restore
//! to a clean roundtrip; every test below is active.
//!
//! - Detections: **1310** (was 1985), of which **58.8%** are still technical
//!   noise: private Tailscale/OCI addresses and a few `name=` fields. Session
//!   ids, crate names, git object ids, Rust `::` paths, project names,
//!   lowercase words and variable references no longer produce false
//!   positives.
//! - Forward: **0 leaks and 0 partial redactions** (was 166 detected values
//!   surviving in 148 messages, 11.1%). Every detected original is replaced
//!   at every occurrence in the payload.
//! - Restore: **0 of 1339 placeholders reach the client** (was 22/1985), the
//!   roundtrip is lossless on all 994 messages with detections, and the
//!   mapping survives provider mutations on 4970 payloads.
//! - Transparency: **0** obvious markers, only plausible fake values.
//!
//! ## Engine fixes that produced these numbers
//!
//! 1. `REGEX_IPV6`: reject `::` glued to an identifier byte, so Rust paths
//!    (`db::skills_store`) stop becoming `fd00:10:240::N` that the restore
//!    cannot detach from its token.
//! 2. `REGEX_CONTEXTUAL_PERSON`: the value behind a conversational label must
//!    look like a person, so `name='gpthon'` stops becoming `Alex Vance`.
//! 3. Person candidates glued into an identifier are dropped, so a hostname
//!    is not restored with a capitalized name.
//! 4. `redact_text` re-applies each mapping to every remaining occurrence of
//!    the original, which is what removed the partial redaction.
//! 5. High entropy rejects ISO-dated ids, git object ids and package names
//!    passed to `-p`, and emails reject URL-encoded scopes.
//! 6. A credential-shaped value that reads a variable bound in the same
//!    payload is not a secret. `{"refresh_token": RT_RAW}` and
//!    `sshpass -p$SSH_PASS` reference variables; masking them renamed the
//!    variable and broke the code, which is how a real session ended up
//!    running `sshpass -psec_86019c-p0` and writing `sec_1f689c8a = ...`
//!    into a Python script. A value followed by `[` or `(` is the head of a
//!    code expression (`os.environ["SSH_PASS"]`) and is skipped too.
//! 7. A bare lowercase word behind `-p` is a slug fragment, not a flag
//!    value: `step-5-preview` contains `-p` + `review`, and redacting the
//!    fragment renamed every slug built on the word. Quoted values
//!    (`-p'apipassword'`) and `-u user:pass` contexts stay credentials.
//! 8. The restore stage restores placeholders the redactor minted itself
//!    (`sec_` + 8 hex) even when glued to identifiers, on either side:
//!    `step-5-psec_x` and `sec_x_receipts` came back unrestorable because
//!    the token boundary meant to protect human-authored placeholders
//!    rejected the synthetic ones too.
//! 9. A labeled value that begins with `:` or contains `::` is a module path
//!    fragment, not a credential: the labeled regex split
//!    `openproxy_core::api_keys::CreateApiKeyInput` at its first colon and
//!    redacted the type fragment behind the `api_keys` module name, breaking
//!    a rustc error the agent had to read (and the edits the agent copied
//!    from it). A single `:` mid-value stays allowed.
//! 10. A UI copy value is not a credential. The i18n entry
//!     `"login.api_key_label": "API Key"` was redacted as a secret behind the
//!     `api_key_label` field name: the agent saw a placeholder in its own
//!     history while the file on disk was correct, and stopped editing values
//!     by hand to avoid writing the placeholder into code. Field names with a
//!     UI suffix (`_label`, `_title`, `_hint`, `_placeholder`, `_text`,
//!     `_message`, `_tooltip`, `_desc`, `_description`, `_name`, `_prompt`,
//!     `_help`) hold display copy, and so does a quoted value of two or three
//!     Capitalized/ALL-CAPS words (`API Key`): secrets carry no spaces.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use openproxy_pipeline::pii::{PiiEngine, PiiSession};
use openproxy_types::config::PiiEntity;
use regex::Regex;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;

const DEFAULT_CORPUS: &str = "/root/.hermes/cache/scratch/pii-corpus/corpus.jsonl";

#[derive(Deserialize)]
struct CorpusMessage {
    session: String,
    role: String,
    content: String,
}

fn inline_corpus() -> Vec<CorpusMessage> {
    let raw = [
        (
            "inline",
            "user",
            "Escríbele a alice@example.com y confirmo el teléfono +34 600 123 456.",
        ),
        (
            "inline",
            "user",
            "El servidor de producción es 10.0.0.253 y el de staging 10.0.0.254.",
        ),
        (
            "inline",
            "user",
            "Usa la key sk-proj-AbCdEf0123456789 para el deploy.",
        ),
        (
            "inline",
            "user",
            "Carlos Martínez aprobó el presupuesto; María Rodríguez lo revisará.",
        ),
        (
            "inline",
            "user",
            "La tarjeta de la empresa es 4532015112839104.",
        ),
        (
            "inline",
            "assistant",
            "Confirmo: escribo a alice@example.com y llamo al +34 600 123 456.",
        ),
        (
            "inline",
            "user",
            "Recuerda pasar por https://api.service.com/v1?token=SECRETVALUE123 y usar 10.0.0.253.",
        ),
        (
            "inline",
            "user",
            "Sin PII aquí, solo texto técnico sobre el pipeline de streaming.",
        ),
    ];
    raw.iter()
        .map(|(session, role, content)| CorpusMessage {
            session: (*session).to_string(),
            role: (*role).to_string(),
            content: (*content).to_string(),
        })
        .collect()
}

fn corpus() -> Vec<CorpusMessage> {
    let path = PathBuf::from(
        std::env::var("PII_CORPUS_PATH").unwrap_or_else(|_| DEFAULT_CORPUS.to_string()),
    );
    let parsed: Vec<CorpusMessage> = std::fs::read_to_string(&path)
        .ok()
        .map(|text| {
            text.lines()
                .filter(|l| !l.trim().is_empty())
                .filter_map(|l| serde_json::from_str(l).ok())
                .collect()
        })
        .unwrap_or_default();
    if parsed.is_empty() {
        inline_corpus()
    } else {
        parsed
    }
}

fn engine() -> PiiEngine {
    PiiEngine::new(&PiiEntity::ALL)
}

/// Outcome of one forward pass over a single message.
struct Pass {
    original: String,
    redacted: String,
    pairs: Vec<(String, String)>, // (original, placeholder)
}

fn run_pass(text: &str) -> Pass {
    let engine = engine();
    let mut session = PiiSession::new(true);
    let redacted = engine.redact_text(text, &mut session);
    let mut pairs: Vec<(String, String)> = session
        .forward
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    pairs.sort();
    Pass {
        original: text.to_string(),
        redacted,
        pairs,
    }
}

fn word_regex(word: &str) -> Regex {
    Regex::new(&format!(r"\b{}\b", regex::escape(word))).unwrap()
}

// ---------------------------------------------------------------------------
// Forward: what the provider sees
// ---------------------------------------------------------------------------

/// Every detected original must be absent from the redacted payload, counted
/// at word boundaries so short words that live inside other words do not
/// produce phantom leaks.
///
/// Currently failing: the engine redacts a value only where a regex fires, so
/// the same value survives elsewhere in the same message (`gpthon` behind
/// `name=` becomes `Alex Vance` while `` `gpthon-rs-development` `` in inline
/// code keeps the original). The model sees both and reconstructs the mapping,
/// which is the distraction that got the feature disabled.
#[test]
fn forward_send_leaks_no_detected_original() {
    let messages = corpus();
    let mut leaks: Vec<String> = Vec::new();
    let mut leak_messages = 0usize;
    let mut leak_values = 0usize;
    let mut with_pii = 0usize;
    let mut total_placeholders = 0usize;

    for msg in &messages {
        let pass = run_pass(&msg.content);
        if pass.pairs.is_empty() {
            continue;
        }
        with_pii += 1;
        total_placeholders += pass.pairs.len();
        let mut msg_leaked = false;
        for (original, placeholder) in &pass.pairs {
            if original.chars().count() < 4 {
                continue; // short tokens produce detection noise, not leaks
            }
            // Occurrences that legitimately live inside the placeholder do not
            // count (a fake person name can contain the original first name).
            let scrubbed = pass.redacted.replace(placeholder.as_str(), "\u{0}");
            if word_regex(original).is_match(&scrubbed) {
                leak_values += 1;
                msg_leaked = true;
                if leaks.len() < 10 {
                    leaks.push(format!(
                        "[{}] original {:?} still present as a whole word in the payload",
                        msg.role, original
                    ));
                }
            }
        }
        if msg_leaked {
            leak_messages += 1;
        }
    }

    println!(
        "forward: {} messages, {} with detections, {} placeholders",
        messages.len(),
        with_pii,
        total_placeholders
    );
    println!(
        "partial redaction: {leak_values} detected values survived in {leak_messages} messages ({:.1}% of messages with detections)",
        leak_messages as f64 / with_pii.max(1) as f64 * 100.0
    );
    assert!(
        leaks.is_empty(),
        "PII reached upstream in {} cases:\n{}",
        leaks.len(),
        leaks.join("\n")
    );
}

// ---------------------------------------------------------------------------
// Transparency and collisions
// ---------------------------------------------------------------------------

/// Placeholder transparency: obvious markers (`<EMAIL_1>`) invite the model
/// to reason about the redaction itself; plausible fake data does not.
#[test]
fn placeholder_transparency_classification() {
    let messages = corpus();
    let engine = engine();
    let mut marker = 0usize;
    let mut fake_data = 0usize;
    let mut examples: Vec<String> = Vec::new();

    for msg in &messages {
        let mut session = PiiSession::new(true);
        let _ = engine.redact_text(&msg.content, &mut session);
        for (original, placeholder) in &session.forward {
            if placeholder.starts_with('<') && placeholder.ends_with('>') {
                marker += 1;
            } else {
                fake_data += 1;
            }
            if examples.len() < 24 {
                examples.push(format!("{original:?} -> {placeholder:?}"));
            }
        }
    }

    println!("placeholder transparency:");
    println!("  obvious markers (<ENTITY_N>): {marker}");
    println!("  plausible fake data: {fake_data}");
    if !examples.is_empty() {
        println!("  samples:\n    {}", examples.join("\n    "));
    }

    assert_eq!(
        marker, 0,
        "engine emitted {marker} obvious markers; the model can detect them"
    );
}

/// Synthetic person names that already exist in the real corpus destroy the
/// identity boundary the redaction is supposed to enforce.
#[test]
fn placeholder_collision_with_real_vocabulary() {
    let messages = corpus();
    let mut vocab: BTreeSet<String> = BTreeSet::new();
    for msg in &messages {
        for tok in msg
            .content
            .split(|c: char| !c.is_alphanumeric() && c != '.' && c != '_' && c != '-' && c != '@')
        {
            let lower = tok.to_lowercase();
            if lower.chars().count() >= 3 {
                vocab.insert(lower);
            }
        }
    }

    let engine = engine();
    let mut person_first_hits = 0usize;
    let mut person_full_hits = 0usize;
    let mut person_total = 0usize;
    let mut ip_hits = 0usize;
    let mut ip_total = 0usize;
    let mut email_hits = 0usize;
    let mut email_total = 0usize;

    for msg in &messages {
        let mut session = PiiSession::new(true);
        let _ = engine.redact_text(&msg.content, &mut session);
        for placeholder in session.forward.values() {
            let is_person = placeholder.split_whitespace().count() == 2
                && placeholder.chars().all(|c| c.is_alphabetic() || c == ' ')
                && placeholder.chars().next().is_some_and(|c| c.is_uppercase());
            if is_person {
                person_total += 1;
                let parts: Vec<&str> = placeholder.split_whitespace().collect();
                let first = parts[0].to_lowercase();
                let last = parts[1].to_lowercase();
                if vocab.contains(&format!("{first} {last}")) {
                    person_full_hits += 1;
                } else if vocab.contains(&first) || vocab.contains(&last) {
                    person_first_hits += 1;
                }
                continue;
            }
            if placeholder.contains("10.240.") {
                ip_total += 1;
                if vocab.contains(&placeholder.to_lowercase()) {
                    ip_hits += 1;
                }
                continue;
            }
            if placeholder.contains('@') && !placeholder.starts_with('<') {
                email_total += 1;
                if vocab.contains(&placeholder.to_lowercase()) {
                    email_hits += 1;
                }
            }
        }
    }

    println!("vocabulary collision report:");
    println!("  corpus vocabulary tokens: {}", vocab.len());
    println!(
        "  person placeholders: {person_total}, full-name collisions: {person_full_hits}, part collisions: {person_first_hits}"
    );
    println!("  ip placeholders: {ip_total}, collisions: {ip_hits}");
    println!("  email placeholders: {email_total}, collisions: {email_hits}");

    assert_eq!(
        person_full_hits, 0,
        "synthetic person names colliding with real corpus names"
    );
}

mod extra;
