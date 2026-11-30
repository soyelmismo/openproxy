use super::*;

/// Overdetection: how much of what the engine redacts is real PII and how
/// much is technical noise. Noise placeholders are what makes a model start
/// reasoning "this value is fake, let me find the real one".
#[test]
fn overdetection_report() {
    let messages = corpus();
    let engine = engine();
    let mut kinds: BTreeMap<&str, usize> = BTreeMap::new();
    let mut samples: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    let mut total = 0usize;

    for msg in &messages {
        let mut session = PiiSession::new(true);
        let _ = engine.redact_text(&msg.content, &mut session);
        for (original, placeholder) in &session.forward {
            total += 1;
            let kind = classify_original(original);
            *kinds.entry(kind).or_insert(0) += 1;
            let bucket = samples.entry(kind).or_default();
            if bucket.len() < 6 {
                bucket.push(format!("{original:?} -> {placeholder:?}"));
            }
        }
    }

    println!("overdetection report ({total} detections):");
    for (kind, count) in &kinds {
        let pct = *count as f64 / total as f64 * 100.0;
        println!("  {kind}: {count} ({pct:.1}%)");
        if let Some(ex) = samples.get(kind) {
            println!("    {}", ex.join("\n    "));
        }
    }
    let noise: usize = kinds
        .iter()
        .filter(|(k, _)| is_noise_kind(k))
        .map(|(_, c)| *c)
        .sum();
    println!(
        "  => technical noise: {noise}/{} ({:.1}%)",
        total,
        noise as f64 / total as f64 * 100.0
    );

    assert!(total > 0, "corpus produced no detections");
}

/// Classify a detected original by shape. The categories are deliberately
/// syntactic so the report needs no external ground truth.
fn classify_original(original: &str) -> &'static str {
    if original.contains("::") {
        return "rust_path_ipv6_false_positive";
    }
    if original.contains('@') {
        return "email_like";
    }
    if original.chars().all(|c| c.is_ascii_digit()) {
        return "numeric_id";
    }
    if original.contains('_') || original.contains('/') {
        return "technical_identifier";
    }
    if original.contains('-') {
        return "technical_identifier";
    }
    if original.chars().all(|c| c.is_alphabetic()) {
        let first = original.chars().next().unwrap_or('a');
        if first.is_uppercase() {
            return "proper_name_candidate";
        }
        return "lowercase_word";
    }
    if original.chars().any(|c| c.is_ascii_digit()) {
        return "technical_identifier";
    }
    "other"
}

fn is_noise_kind(kind: &&str) -> bool {
    matches!(
        *kind,
        "rust_path_ipv6_false_positive" | "technical_identifier" | "lowercase_word"
    )
}

// ---------------------------------------------------------------------------
// Restore: what the client sees
// ---------------------------------------------------------------------------

/// Density report: how saturated a message gets once PII is replaced.
#[test]
fn redaction_density_report() {
    let messages = corpus();
    let engine = engine();
    let mut by_entity: BTreeMap<String, usize> = BTreeMap::new();
    let mut with_pii = 0usize;
    let mut dense_messages = 0usize;
    let mut max_placeholders = 0usize;
    let mut total_chars_with_pii = 0usize;

    for msg in &messages {
        let mut session = PiiSession::new(true);
        let _ = engine.redact_text(&msg.content, &mut session);
        let n = session.forward.len();
        if n == 0 {
            continue;
        }
        with_pii += 1;
        total_chars_with_pii += msg.content.chars().count();
        for entity in PiiEntity::ALL {
            if let Some(&c) = session.counts.get(&entity)
                && c > 0
            {
                *by_entity.entry(entity.as_str().to_string()).or_insert(0) += c;
            }
        }
        if n >= 3 {
            dense_messages += 1;
        }
        max_placeholders = max_placeholders.max(n);
    }

    let total_ph: usize = by_entity.values().sum();
    let density = if total_chars_with_pii == 0 {
        0.0
    } else {
        total_ph as f64 / total_chars_with_pii as f64 * 1000.0
    };

    println!("density report:");
    println!(
        "  messages: {} (with detections: {with_pii})",
        messages.len()
    );
    println!("  entities: {by_entity:?}");
    println!("  messages with >=3 placeholders: {dense_messages}");
    println!("  max placeholders in one message: {max_placeholders}");
    println!("  placeholders per 1000 chars: {density:.2}");

    assert!(with_pii > 0, "corpus produced no redaction at all");
}

// ---------------------------------------------------------------------------
// Known engine bugs: restore direction
//
// Root cause of every failure below: the IPv6 regex ends with a bare `::`
// alternative, so Rust path separators (`db::skills_store`) are matched as
// IPv6 and replaced by `fd00:10:240::N`, glued to the adjacent identifier.
// The restore boundary check then refuses to fire and the synthetic value
// reaches the client. `REGEX_CONTEXTUAL_PERSON` adds the same noise from any
// `name=`/`name:` field (`serde_json` -> `Alex Vance_json`).
// ---------------------------------------------------------------------------

fn word_count(s: &str) -> usize {
    s.split_whitespace().count()
}

/// First differing character between two strings, with surrounding context,
/// so a restore failure can be diagnosed from the test output alone.
fn first_difference(original: &str, restored: &str) -> String {
    let mut oi = original.char_indices();
    let mut ri = restored.char_indices();
    loop {
        match (oi.next(), ri.next()) {
            (None, None) => return "identical by char, different by length".to_string(),
            (None, Some((i, c))) => {
                return format!(
                    "restored has extra {c:?} at byte {i} near {:?}",
                    &restored[i.saturating_sub(24)..(i + 24).min(restored.len())]
                );
            }
            (Some((i, c)), None) => {
                return format!(
                    "restored dropped {c:?} at byte {i} near {:?}",
                    &original[i.saturating_sub(24)..(i + 24).min(original.len())]
                );
            }
            (Some((_oi, oc)), Some((_ri, rc))) if oc == rc => continue,
            (Some((oi, oc)), Some((ri, rc))) => {
                return format!(
                    "original {oc:?}@{oi} vs restored {rc:?}@{ri} near {:?} | {:?}",
                    &original[oi.saturating_sub(24)..(oi + 24).min(original.len())],
                    &restored[ri.saturating_sub(24)..(ri + 24).min(restored.len())]
                );
            }
        }
    }
}

/// Placeholders that survive into the client payload. Each one is a synthetic
/// value the user sees instead of the real one: the recover direction failed.
#[test]
fn restore_recovers_every_placeholder() {
    let messages = corpus();
    let mut survivors: Vec<String> = Vec::new();
    let mut total_placeholders = 0usize;
    let mut survivor_values = 0usize;

    for msg in &messages {
        let pass = run_pass(&msg.content);
        if pass.pairs.is_empty() {
            continue;
        }
        let engine = engine();
        let mut session = PiiSession::new(true);
        let _ = engine.redact_text(&msg.content, &mut session);
        let restored = session.restore_text(&pass.redacted);
        total_placeholders += pass.pairs.len();
        for (original, placeholder) in &pass.pairs {
            if original.chars().count() < 4 {
                continue;
            }
            // A placeholder still present in the restored text never came back.
            if placeholder.contains(original.as_str()) {
                continue; // the original is a substring of the synthetic value
            }
            if restored.contains(placeholder.as_str()) {
                survivor_values += 1;
                if survivors.len() < 15 {
                    survivors.push(format!(
                        "[{}] {placeholder:?} reached the client (original {original:?})",
                        msg.role
                    ));
                }
            }
        }
    }

    println!("restore survivors: {total_placeholders} placeholders emitted");
    println!(
        "synthetic values that reached the client: {survivor_values} ({:.1}% of emitted placeholders)",
        survivor_values as f64 / total_placeholders.max(1) as f64 * 100.0
    );
    assert!(
        survivors.is_empty(),
        "synthetic values leaked to the client in {} cases:\n{}",
        survivors.len(),
        survivors.join("\n")
    );
}

#[test]
fn restore_roundtrip_is_lossless() {
    let messages = corpus();
    let mut failures: Vec<String> = Vec::new();
    let mut checked = 0usize;

    for msg in &messages {
        let pass = run_pass(&msg.content);
        if pass.pairs.is_empty() {
            continue;
        }
        checked += 1;
        let engine = engine();
        let mut session = PiiSession::new(true);
        let _ = engine.redact_text(&msg.content, &mut session);
        let restored = session.restore_text(&pass.redacted);
        if restored != pass.original && failures.len() < 10 {
            failures.push(format!(
                "[{}] roundtrip mismatch:\n  original: {:?}\n  restored: {:?}",
                msg.role, pass.original, restored
            ));
        }
    }

    println!("restore roundtrip: {checked} messages with detections checked");
    assert!(
        failures.is_empty(),
        "restore lost fidelity in {} messages:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

#[test]
fn restore_survives_provider_mutations() {
    let messages = corpus();
    let mut failures: Vec<String> = Vec::new();
    let mut checked = 0usize;

    for msg in &messages {
        let pass = run_pass(&msg.content);
        if pass.pairs.is_empty() {
            continue;
        }

        let mutations: Vec<(&str, String)> = vec![
            ("uppercase", pass.redacted.to_uppercase()),
            ("lowercase", pass.redacted.to_lowercase()),
            ("markdown-bold", wrap_all(&pass.redacted, "**", "**")),
            ("quoted", wrap_all(&pass.redacted, "\"", "\"")),
            ("parenthesized", wrap_all(&pass.redacted, "(", ")")),
        ];

        for (label, mutated) in &mutations {
            checked += 1;
            let engine = engine();
            let mut session = PiiSession::new(true);
            let _ = engine.redact_text(&msg.content, &mut session);
            let restored = session.restore_text(mutated);
            for (original, placeholder) in &pass.pairs {
                if original.chars().count() < 4 {
                    continue;
                }
                if restored.contains(placeholder.as_str())
                    && !placeholder.contains(original.as_str())
                    && failures.len() < 10
                {
                    failures.push(format!(
                        "[{label}] placeholder {placeholder:?} survived restore"
                    ));
                }
            }
        }
    }

    println!("restore mutations: {checked} mutated payloads checked");
    assert!(
        failures.is_empty(),
        "restore failed under provider mutations in {} cases:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

fn wrap_all(text: &str, open: &str, close: &str) -> String {
    text.split_whitespace()
        .map(|tok| {
            if tok.contains('@')
                || tok.contains("10.240.")
                || tok.starts_with("sec_")
                || tok.starts_with("sk-")
                || tok.starts_with("+1-")
                || (tok.chars().all(|c| c.is_ascii_digit()) && tok.len() >= 12)
            {
                format!("{open}{tok}{close}")
            } else {
                tok.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Multi-turn stability: within one request the same original must map to the
/// same placeholder on every turn, and each turn must restore cleanly.
#[test]
fn multi_turn_placeholder_stability() {
    let messages = corpus();
    let mut by_session: BTreeMap<String, Vec<&CorpusMessage>> = BTreeMap::new();
    for msg in &messages {
        by_session.entry(msg.session.clone()).or_default().push(msg);
    }
    let sequences: Vec<(String, Vec<&CorpusMessage>)> = by_session
        .into_iter()
        .filter(|(_, msgs)| msgs.len() >= 3)
        .collect();
    assert!(
        !sequences.is_empty(),
        "corpus has no multi-turn sequence to check"
    );

    let engine = engine();
    let mut inconsistent: Vec<String> = Vec::new();
    let mut restore_failures: Vec<String> = Vec::new();
    let mut turns_checked = 0usize;

    for (session_id, msgs) in &sequences {
        let mut pii_session = PiiSession::new(true);
        let mut seen: HashMap<String, String> = HashMap::new();
        for msg in msgs {
            let redacted = engine.redact_text(&msg.content, &mut pii_session);
            let restored = pii_session.restore_text(&redacted);
            turns_checked += 1;
            if restored != msg.content && restore_failures.len() < 10 {
                restore_failures.push(format!(
                    "[{session_id}/{}] restore mismatch ({} words original, {} restored)\n    {}",
                    msg.role,
                    word_count(&msg.content),
                    word_count(&restored),
                    first_difference(&msg.content, &restored)
                ));
            }
            for (original, placeholder) in &pii_session.forward {
                if original.chars().count() < 4 {
                    continue;
                }
                if let Some(prev) = seen.get(original)
                    && prev != placeholder
                    && inconsistent.len() < 10
                {
                    inconsistent.push(format!(
                        "[{session_id}] original {original:?} mapped to {prev:?} then {placeholder:?}"
                    ));
                }
                seen.insert(original.clone(), placeholder.clone());
            }
        }
    }

    println!(
        "multi-turn: {} sequences, {} turns checked",
        sequences.len(),
        turns_checked
    );
    assert!(
        inconsistent.is_empty(),
        "unstable placeholder mapping:\n{}",
        inconsistent.join("\n")
    );
    assert!(
        restore_failures.is_empty(),
        "restore lost fidelity in {} turns:\n{}",
        restore_failures.len(),
        restore_failures.join("\n")
    );
}
