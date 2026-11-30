use std::fmt::Write;

/// Pre-compiled truncation configuration, built once at startup alongside its
/// owning `CompiledFilter` and shared through `Arc<CompiledFilter>`.
/// `priority_patterns` holds compiled regexes, so no per-call `Regex::new`
/// loop runs.
pub struct CompiledTruncateConfig {
    pub max_lines: usize,
    pub head_lines: usize,
    pub tail_lines: usize,
    pub priority_patterns: Box<[regex::Regex]>,
}

/// Escribe el tramo central de una truncación, añadiendo las líneas que casan
/// con `patterns` y que no están ya en `head` ni en `tail`.
///
/// Cuenta saltos con `memchr::memchr_iter` para el fast path sin materializar
/// un `Vec<&str>`, escribe en una sola `String`, y preserva la semántica exacta
/// de `split('\n')` (un salto final produce un elemento vacío final).
fn append_priority_middle(
    out: &mut String,
    middle: &[&str],
    head: &[&str],
    tail: &[&str],
    patterns: &[regex::Regex],
) {
    for l in middle {
        let is_priority = patterns.iter().any(|r| r.is_match(l));
        let already = head.contains(l) || tail.contains(l);
        if is_priority && !already {
            out.push('\n');
            out.push_str(l);
        }
    }
}

fn assemble_truncated_output(
    head: &[&str],
    middle: &[&str],
    tail: &[&str],
    dropped: usize,
    patterns: &[regex::Regex],
    est_capacity: usize,
) -> String {
    let mut out = String::with_capacity(est_capacity);
    let mut first = true;
    for l in head {
        if !first {
            out.push('\n');
        }
        out.push_str(l);
        first = false;
    }
    if !first {
        out.push('\n');
    }
    let _ = write!(out, "[rtk:truncated {dropped} lines]");
    append_priority_middle(&mut out, middle, head, tail, patterns);
    for l in tail {
        out.push('\n');
        out.push_str(l);
    }
    out
}

/// Trunca texto manteniendo head + priority + tail, con marcador.
///
/// Receives a `&CompiledTruncateConfig` whose `priority_patterns` are
/// already-compiled regexes — no per-call `Regex::new` is performed.
///
/// The function:
///  - Counts newlines via `memchr::memchr_iter` (SIMD-accelerated) to take
///    the early-return fast path without materializing a `Vec<&str>`.
///  - Writes the result directly into a single `String` (no
///    `Vec<String>` + `join`).
///  - Preserves the exact `split('\n')` semantics of the original
///    implementation (a trailing newline yields a trailing empty element).
pub fn smart_truncate(text: &str, config: &CompiledTruncateConfig) -> (String, bool, usize) {
    let line_count = memchr::memchr_iter(b'\n', text.as_bytes()).count() + 1;
    if line_count <= config.max_lines {
        return (text.to_string(), false, 0);
    }

    let lines: Vec<&str> = text.split('\n').collect();
    let head_end = config.head_lines.min(lines.len());
    let head = &lines[..head_end];
    let tail_start = lines.len().saturating_sub(config.tail_lines);
    let tail = &lines[tail_start..];

    let middle_start = head_end.min(tail_start);
    let middle = &lines[middle_start..tail_start];
    let dropped = lines.len().saturating_sub(head.len() + tail.len());

    let mut est = text.len() / 2;
    if !text.is_char_boundary(est) {
        est = text.floor_char_boundary(est);
    }
    let out =
        assemble_truncated_output(head, middle, tail, dropped, &config.priority_patterns, est);

    (out, true, dropped)
}

#[cfg(test)]
#[path = "../../tests/unit/rtk__smart_truncate.rs"]
mod tests;
