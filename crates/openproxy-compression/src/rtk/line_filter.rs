use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::LazyLock;

use super::smart_truncate::{CompiledTruncateConfig, smart_truncate};
use crate::text_search::strip_ansi_csi as strip_ansi;

// Compiled filter structs

/// A filter with all patterns pre-compiled and rule names pre-computed.
///
/// Built once at startup in a `std::sync::LazyLock` and shared through
/// `&'static CompiledFilter`, so no per-message struct reconstruction or
/// `regex::Regex::new` call happens. The `rule_*` fields are compile-time
/// `&'static str` literals built with `concat!`.
pub struct CompiledFilter {
    pub id: &'static str,
    pub strip_ansi: bool,
    pub filter_stderr: bool,
    /// `(compiled_regex, replacement)` pairs. Replacement is a static
    /// literal for every builtin/generic filter.
    pub replace: Box<[(regex::Regex, &'static str)]>,
    pub match_output: Box<[CompiledMatchOutputRule]>,
    pub strip_patterns: regex::RegexSet,
    pub keep_patterns: regex::RegexSet,
    pub collapse_patterns: regex::RegexSet,
    pub truncate_line_at: usize,
    pub on_empty: &'static str,
    pub truncate: Option<CompiledTruncateConfig>,
    // Pre-computed rule names, so no `format!("{}::xxx", filter.id)` per call.
    pub rule_strip_ansi: &'static str,
    pub rule_filter_stderr: &'static str,
    pub rule_replace: &'static str,
    pub rule_match_output: &'static str,
    pub rule_strip: &'static str,
    pub rule_keep: &'static str,
    pub rule_collapse: &'static str,
    pub rule_truncate_line: &'static str,
    pub rule_truncate: &'static str,
    pub rule_on_empty: &'static str,
}

/// Short-circuit rule: if `re` matches and `unless` (if present) does not,
/// replace the entire output with `message`.
pub struct CompiledMatchOutputRule {
    pub re: regex::Regex,
    pub message: &'static str,
    pub unless: Option<regex::Regex>,
}

// Construction helpers

/// Compila un patrón regex y entra en pánico ante un error. Solo se invoca al
/// construir filtros y todos los patrones son literales estáticos, así que un
/// error de compilación es un bug de programación que debe tumbar el arranque.
fn compile_re(pattern: &str) -> regex::Regex {
    regex::Regex::new(pattern).unwrap_or_else(|e| panic!("invalid filter pattern {pattern:?}: {e}"))
}

/// Compila un conjunto de patrones regex en un único `RegexSet` para evaluar
/// toda una etapa en una sola pasada.
fn compile_re_set(patterns: &[&str]) -> regex::RegexSet {
    regex::RegexSet::new(patterns)
        .unwrap_or_else(|e| panic!("invalid filter pattern set {patterns:?}: {e}"))
}

macro_rules! compiled_filter {
    (@set $b:ident, strip_ansi, $v:expr) => { $b.strip_ansi = $v; };
    (@set $b:ident, filter_stderr, $v:expr) => { $b.filter_stderr = $v; };
    (@set $b:ident, replace, [$(($re:literal, $rep:literal)),* $(,)?]) => {
        $b.replace = vec![$((compile_re($re), $rep)),*].into_boxed_slice();
    };
    (@set $b:ident, match_output, [$({ re: $re:literal, msg: $msg:literal, unless: $unless:literal $(,)? }),* $(,)?]) => {
        $b.match_output = vec![$(CompiledMatchOutputRule {
            re: compile_re($re),
            message: $msg,
            unless: Some(compile_re($unless)),
        }),*].into_boxed_slice();
    };
    (@set $b:ident, match_output, [$({ re: $re:literal, msg: $msg:literal $(,)? }),* $(,)?]) => {
        $b.match_output = vec![$(CompiledMatchOutputRule {
            re: compile_re($re),
            message: $msg,
            unless: None,
        }),*].into_boxed_slice();
    };
    (@set $b:ident, strip, [$($p:literal),* $(,)?]) => {
        $b.strip_patterns = compile_re_set(&[$($p),*]);
    };
    (@set $b:ident, keep, [$($p:literal),* $(,)?]) => {
        $b.keep_patterns = compile_re_set(&[$($p),*]);
    };
    (@set $b:ident, collapse, [$($p:literal),* $(,)?]) => {
        $b.collapse_patterns = compile_re_set(&[$($p),*]);
    };
    (@set $b:ident, truncate_line_at, $v:literal) => { $b.truncate_line_at = $v; };
    (@set $b:ident, on_empty, $v:literal) => { $b.on_empty = $v; };
    (@set $b:ident, truncate, { max: $max:literal, head: $head:literal, tail: $tail:literal, priority: [$($pri:literal),* $(,)?] $(,)? }) => {
        $b.truncate = Some(CompiledTruncateConfig {
            max_lines: $max,
            head_lines: $head,
            tail_lines: $tail,
            priority_patterns: vec![$(compile_re($pri)),*].into_boxed_slice(),
        });
    };
    (@set $b:ident, truncate, { max: $max:literal, head: $head:literal, tail: $tail:literal $(,)? }) => {
        $b.truncate = Some(CompiledTruncateConfig {
            max_lines: $max,
            head_lines: $head,
            tail_lines: $tail,
            priority_patterns: Box::new([]),
        });
    };

    (id: $id:literal, $($field:ident : $val:tt),* $(,)?) => {{
        struct Builder {
            strip_ansi: bool,
            filter_stderr: bool,
            replace: Box<[(regex::Regex, &'static str)]>,
            match_output: Box<[CompiledMatchOutputRule]>,
            strip_patterns: regex::RegexSet,
            keep_patterns: regex::RegexSet,
            collapse_patterns: regex::RegexSet,
            truncate_line_at: usize,
            on_empty: &'static str,
            truncate: Option<CompiledTruncateConfig>,
        }
        let mut b = Builder {
            strip_ansi: true,
            filter_stderr: false,
            replace: Box::new([]),
            match_output: Box::new([]),
            strip_patterns: regex::RegexSet::empty(),
            keep_patterns: regex::RegexSet::empty(),
            collapse_patterns: regex::RegexSet::empty(),
            truncate_line_at: 0,
            on_empty: "",
            truncate: None,
        };
        $(
            compiled_filter!(@set b, $field, $val);
        )*
        CompiledFilter {
            id: $id,
            strip_ansi: b.strip_ansi,
            filter_stderr: b.filter_stderr,
            replace: b.replace,
            match_output: b.match_output,
            strip_patterns: b.strip_patterns,
            keep_patterns: b.keep_patterns,
            collapse_patterns: b.collapse_patterns,
            truncate_line_at: b.truncate_line_at,
            on_empty: b.on_empty,
            truncate: b.truncate,
            rule_strip_ansi: concat!($id, "::strip_ansi"),
            rule_filter_stderr: concat!($id, "::filter_stderr"),
            rule_replace: concat!($id, "::replace"),
            rule_match_output: concat!($id, "::match_output"),
            rule_strip: concat!($id, "::strip"),
            rule_keep: concat!($id, "::keep"),
            rule_collapse: concat!($id, "::collapse"),
            rule_truncate_line: concat!($id, "::truncate_line"),
            rule_truncate: concat!($id, "::truncate"),
            rule_on_empty: concat!($id, "::on_empty"),
        }
    }};
}

static STDERR_RE: LazyLock<regex::Regex> =
    LazyLock::new(|| openproxy_types::static_regex!(r"(?m)^\s*(?:stderr|err)\s*(?:\||:)\s*"));

fn filter_stderr_prefixes(text: &str) -> Cow<'_, str> {
    STDERR_RE.replace_all(text, "")
}

// Unified RTK Rules & Filter Registry

/// A unified RTK rule binding a command identifier, its detector function, and its optional compiled filter builder.
#[derive(Clone, Copy)]
pub struct RtkCommandRule {
    pub id: &'static str,
    pub detector: super::command_detector::DetectorFn,
    pub filter_builder: Option<fn() -> CompiledFilter>,
}

#[macro_export]
macro_rules! define_rtk_rule {
    ($id:literal, detector: $detector:expr, filter: $filter:expr) => {
        $crate::rtk::line_filter::RtkCommandRule {
            id: $id,
            detector: $detector,
            filter_builder: Some($filter),
        }
    };
    ($id:literal, detector: $detector:expr) => {
        $crate::rtk::line_filter::RtkCommandRule {
            id: $id,
            detector: $detector,
            filter_builder: None,
        }
    };
}

/// Unified registry of all RTK command rules pairing detectors with their filters.
pub static RTK_RULES: &[RtkCommandRule] = &[
    define_rtk_rule!("git-status", detector: super::command_detector::detect_git_status, filter: make_git_status_filter),
    define_rtk_rule!("git-diff", detector: super::command_detector::detect_git_diff, filter: make_git_diff_filter),
    define_rtk_rule!("git-log", detector: super::command_detector::detect_git_log),
    define_rtk_rule!("git-branch", detector: super::command_detector::detect_git_branch),
    define_rtk_rule!("cargo-test", detector: super::command_detector::detect_cargo_test, filter: make_cargo_test_filter),
    define_rtk_rule!("cargo-build", detector: super::command_detector::detect_cargo_build),
    define_rtk_rule!("npm-test", detector: super::command_detector::detect_npm_test, filter: make_npm_test_filter),
    define_rtk_rule!("npm-install", detector: super::command_detector::detect_npm_install),
    define_rtk_rule!("docker-ps", detector: super::command_detector::detect_docker_ps, filter: make_docker_ps_filter),
    define_rtk_rule!("docker-logs", detector: super::command_detector::detect_docker_logs),
    define_rtk_rule!("kubernetes", detector: super::command_detector::detect_kubernetes),
    define_rtk_rule!("shell-ls", detector: super::command_detector::detect_shell_ls, filter: make_shell_ls_filter),
    define_rtk_rule!("shell-grep", detector: super::command_detector::detect_shell_grep),
    define_rtk_rule!("error-stacktrace", detector: super::command_detector::detect_error_stacktrace, filter: make_error_stacktrace_filter),
    define_rtk_rule!("generic-error", detector: super::command_detector::detect_generic_error, filter: make_generic_error_filter),
];

// Static filter registry, built once on first access and shared through
// `&'static CompiledFilter`. Insertion order is irrelevant: `get_builtin_filter`
// does one `HashMap::get`.

pub static BUILTIN_FILTERS: LazyLock<HashMap<&'static str, CompiledFilter>> = LazyLock::new(|| {
    let mut m = HashMap::with_capacity(RTK_RULES.len());
    for rule in RTK_RULES {
        if let Some(builder) = rule.filter_builder {
            m.insert(rule.id, builder());
        }
    }
    m
});

pub static GENERIC_FILTER: LazyLock<CompiledFilter> = LazyLock::new(make_generic_filter);

/// Obtiene el filtro built-in para un tipo de comando detectado: una referencia
/// estática `&'static CompiledFilter`, sin reconstruir structs ni clonar `Arc`.
pub fn get_builtin_filter(detected_id: &str) -> Option<&'static CompiledFilter> {
    BUILTIN_FILTERS.get(detected_id)
}

/// Obtiene el filtro genérico de propósito general: una referencia estática
/// `&'static CompiledFilter` que apunta a la única instancia `GENERIC_FILTER` del proceso.
pub fn get_generic_filter() -> &'static CompiledFilter {
    &GENERIC_FILTER
}

// Builtin filter constructors. Each `make_*_filter` runs once per process
// lifetime, from inside the `LazyLock::new` closure of `BUILTIN_FILTERS` /
// `GENERIC_FILTER`. Any divergence from these patterns is a bug.

fn make_git_status_filter() -> CompiledFilter {
    compiled_filter!(
        id: "git-status",
        strip: [r"^\s*(\(use .*\))$", r"^\s*$"],
        keep: [
            r"^On branch ",
            r"^Your branch ",
            r"^Changes ",
            r"^Untracked files:",
            r"^\s*(modified|new file|deleted|renamed):",
            r"^\s*[MADRCU?!]{1,2}\s+",
            r"nothing (added|committed)",
        ],
        truncate: {
            max: 60,
            head: 15,
            tail: 15,
            priority: [r"(?i)(modified|deleted|Untracked)"],
        },
    )
}

fn make_git_diff_filter() -> CompiledFilter {
    compiled_filter!(
        id: "git-diff",
        strip: [r"^\s*$"],
        keep: [
            r"^diff --git ",
            r"^index ",
            r"^--- ",
            r"^\+\+\+ ",
            r"^@@ ",
            r"^[+-]",
        ],
        truncate: {
            max: 100,
            head: 25,
            tail: 25,
            priority: [r"^@@ "],
        },
    )
}

fn make_cargo_test_filter() -> CompiledFilter {
    compiled_filter!(
        id: "cargo-test",
        match_output: [{
            re: r"test result:.*ok\b",
            msg: "✓ all tests passed",
            unless: r"(?:FAILED|error\[|panicked at)",
        }],
        strip: [
            r"^\s*$",
            r"^\s*(Compiling|Finished|warning:)",
            r"^\s*(running \d+ tests?)",
        ],
        keep: [
            r"^test .* FAILED",
            r"^test result:",
            r"^failures:",
            r"^\s+-->",
            r"^error\[",
        ],
        on_empty: "✓ all tests passed",
        truncate: {
            max: 60,
            head: 5,
            tail: 10,
            priority: [r"(?i)(FAILED|error|panic)"],
        },
    )
}

fn make_npm_test_filter() -> CompiledFilter {
    compiled_filter!(
        id: "npm-test",
        match_output: [{
            re: r"Tests:\s+\d+\s+passed",
            msg: "✓ tests passed",
            unless: r"failed",
        }],
        strip: [r"^\s*$", r"^\s*(PASS|FAIL)\s+"],
        keep: [
            r"FAIL\s+",
            r"✖\s+",
            r"×\s+",
            r"❯\s+",
            r"✓\s+",
        ],
        on_empty: "✓ tests passed",
        truncate: {
            max: 60,
            head: 5,
            tail: 10,
            priority: [r"(?i)(FAIL|error|✖)"],
        },
    )
}

fn make_docker_ps_filter() -> CompiledFilter {
    compiled_filter!(
        id: "docker-ps",
        keep: [r"^CONTAINER ID", r"^[0-9a-f]{12}"],
        on_empty: "(no containers)",
        truncate: {
            max: 50,
            head: 10,
            tail: 5,
        },
    )
}

fn make_error_stacktrace_filter() -> CompiledFilter {
    compiled_filter!(
        id: "error-stacktrace",
        keep: [
            r"^(thread|panicked|Error|error)",
            r"^\s+at ",
            r"^\s+\d+:",
            r"^\s+\[",
            r"^Caused by:",
            r"^  .*: ",
        ],
        collapse: [r"^\s+at "],
        truncate_line_at: 200,
        truncate: {
            max: 50,
            head: 5,
            tail: 5,
            priority: [r"(?i)(panicked|fatal|Error)"],
        },
    )
}

fn make_shell_ls_filter() -> CompiledFilter {
    compiled_filter!(
        id: "shell-ls",
        replace: [(r"^total \d+", "")],
        strip: [r"^\s*$"],
        on_empty: "(empty directory)",
        truncate: {
            max: 80,
            head: 20,
            tail: 10,
        },
    )
}

fn make_generic_error_filter() -> CompiledFilter {
    compiled_filter!(
        id: "generic-error",
        keep: [r"(?i)(error|failed|exception|traceback|panic|FAIL)"],
        truncate: {
            max: 30,
            head: 5,
            tail: 5,
            priority: [r"(?i)(error|failed)"],
        },
    )
}

fn make_generic_filter() -> CompiledFilter {
    compiled_filter!(
        id: "generic",
        filter_stderr: true,
        strip: [r"^\s*$", r"^\s*(warning:)"],
        truncate: {
            max: 120,
            head: 15,
            tail: 10,
            priority: [r"(?i)(error|failed|warning)"],
        },
    )
}

// Filter pipeline

fn apply_cleanups_and_replaces(
    result: &mut Cow<'_, str>,
    filter: &CompiledFilter,
    applied: &mut Vec<&'static str>,
) {
    if filter.strip_ansi
        && let Cow::Owned(s) = strip_ansi(result)
    {
        applied.push(filter.rule_strip_ansi);
        *result = Cow::Owned(s);
    }
    if filter.filter_stderr
        && let Cow::Owned(filtered) = filter_stderr_prefixes(result)
        && filtered != result.as_ref()
    {
        applied.push(filter.rule_filter_stderr);
        *result = Cow::Owned(filtered);
    }
    for (re, replacement) in &filter.replace {
        if let Cow::Owned(replaced) = re.replace_all(result, *replacement)
            && replaced != result.as_ref()
        {
            applied.push(filter.rule_replace);
            *result = Cow::Owned(replaced);
        }
    }
}

fn check_match_output_stage(
    result: &str,
    filter: &CompiledFilter,
    applied: &mut Vec<&'static str>,
) -> Option<&'static str> {
    for rule in &filter.match_output {
        if rule.re.is_match(result) {
            let should_skip = rule.unless.as_ref().is_some_and(|u| u.is_match(result));
            if !should_skip {
                applied.push(filter.rule_match_output);
                return Some(rule.message);
            }
        }
    }
    None
}

const MAX_SCRATCH_CAP: usize = 64 * 1024;

thread_local! {
    static LINE_SPANS_BUF: std::cell::RefCell<Vec<(usize, usize)>> = const { std::cell::RefCell::new(Vec::new()) };
    static SEEN_COLLAPSE_SET: std::cell::RefCell<std::collections::HashSet<u64>> = std::cell::RefCell::new(std::collections::HashSet::new());
    static OUTPUT_BUF: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

fn apply_line_filtering_pipeline(
    result: &mut Cow<'_, str>,
    filter: &CompiledFilter,
    applied: &mut Vec<&'static str>,
) {
    let has_strip = !filter.strip_patterns.is_empty();
    let has_keep = !filter.keep_patterns.is_empty();
    let has_collapse = !filter.collapse_patterns.is_empty();
    let has_line_trunc = filter.truncate_line_at > 0;

    if !has_strip && !has_keep && !has_collapse && !has_line_trunc {
        return;
    }

    let replacement = LINE_SPANS_BUF.with_borrow_mut(|line_spans| -> Option<String> {
        line_spans.clear();
        let src = result.as_ref();
        let base = src.as_ptr() as usize;
        for line in src.lines() {
            let start = line.as_ptr() as usize - base;
            let end = start + line.len();
            line_spans.push((start, end));
        }

        let mut modified = false;

        if has_strip {
            let before_len = line_spans.len();
            line_spans.retain(|&(start, end)| !filter.strip_patterns.is_match(&src[start..end]));
            if line_spans.len() != before_len {
                applied.push(filter.rule_strip);
                modified = true;
            }
        }

        if has_keep {
            let mut kept_spans = Vec::with_capacity(line_spans.len());
            for &(start, end) in &*line_spans {
                if filter.keep_patterns.is_match(&src[start..end]) {
                    kept_spans.push((start, end));
                }
            }
            if !kept_spans.is_empty() {
                *line_spans = kept_spans;
                applied.push(filter.rule_keep);
                modified = true;
            }
        }

        if has_collapse {
            let before_len = line_spans.len();
            SEEN_COLLAPSE_SET.with_borrow_mut(|seen| {
                seen.clear();
                line_spans.retain(|&(start, end)| {
                    let line = &src[start..end];
                    if filter.collapse_patterns.is_match(line) {
                        use std::hash::{DefaultHasher, Hash, Hasher};
                        let mut hasher = DefaultHasher::new();
                        line.trim().hash(&mut hasher);
                        let hash = hasher.finish();
                        if !seen.insert(hash) {
                            return false;
                        }
                    }
                    true
                });
                seen.clear();
                if seen.capacity() > MAX_SCRATCH_CAP {
                    seen.shrink_to(MAX_SCRATCH_CAP);
                }
            });
            if line_spans.len() != before_len {
                applied.push(filter.rule_collapse);
                modified = true;
            }
        }

        let mut any_truncated = false;
        if has_line_trunc {
            for &(start, end) in &*line_spans {
                let line = &src[start..end];
                if let Some(cut) = find_cut_byte(line, filter.truncate_line_at)
                    && cut < line.len()
                {
                    any_truncated = true;
                    break;
                }
            }
            if any_truncated {
                applied.push(filter.rule_truncate_line);
            }
        }

        let out_text = if modified || any_truncated {
            OUTPUT_BUF.with_borrow_mut(|out| {
                out.clear();
                out.reserve(src.len());
                let mut first = true;
                for &(start, end) in &*line_spans {
                    if !first {
                        out.push('\n');
                    }
                    first = false;
                    let line = &src[start..end];
                    if any_truncated {
                        let t = truncate_unicode_safe(line, filter.truncate_line_at);
                        out.push_str(&t);
                    } else {
                        out.push_str(line);
                    }
                }
                let changed_text = (out.as_str() != src).then(|| out.clone());
                out.clear();
                if out.capacity() > MAX_SCRATCH_CAP {
                    out.shrink_to(MAX_SCRATCH_CAP);
                }
                changed_text
            })
        } else {
            None
        };

        line_spans.clear();
        if line_spans.capacity() > MAX_SCRATCH_CAP {
            line_spans.shrink_to(MAX_SCRATCH_CAP);
        }
        out_text
    });

    if let Some(new_text) = replacement {
        *result = Cow::Owned(new_text);
    }
}

fn apply_truncation_stages(
    result: &mut Cow<'_, str>,
    filter: &CompiledFilter,
    applied: &mut Vec<&'static str>,
) {
    if let Some(ref tc) = filter.truncate
        && let Some((truncated, _dropped)) = smart_truncate(result, tc)
    {
        applied.push(filter.rule_truncate);
        *result = Cow::Owned(truncated);
    }
    if result.trim().is_empty() && !filter.on_empty.is_empty() {
        applied.push(filter.rule_on_empty);
        *result = Cow::Owned(filter.on_empty.to_string());
    }
}

/// Aplica el pipeline de filtrado de un `CompiledFilter` al texto.
///
/// Returns `(filtered_text, applied_rule_names)`, each rule name a
/// pre-computed `&'static str` (e.g. `"git-status::strip_ansi"`) with no
/// `format!` allocation per call. Returns `Cow::Borrowed(text)` with zero
/// allocations when no stage modifies the input.
pub fn apply_line_filter<'a>(
    text: &'a str,
    filter: &CompiledFilter,
) -> (Cow<'a, str>, Vec<&'static str>) {
    let mut applied_rules: Vec<&'static str> = Vec::new();
    let mut result = Cow::Borrowed(text);

    apply_cleanups_and_replaces(&mut result, filter, &mut applied_rules);
    if let Some(short_circuit) = check_match_output_stage(&result, filter, &mut applied_rules) {
        let out = if short_circuit == text {
            Cow::Borrowed(text)
        } else {
            Cow::Owned(short_circuit.to_string())
        };
        return (out, applied_rules);
    }
    apply_line_filtering_pipeline(&mut result, filter, &mut applied_rules);
    apply_truncation_stages(&mut result, filter, &mut applied_rules);

    (result, applied_rules)
}

fn find_cut_byte(s: &str, max_chars: usize) -> Option<usize> {
    let target_cut = if max_chars > 3 {
        max_chars - 3
    } else {
        max_chars
    };
    let mut cut_byte = None;
    let mut count = 0;
    for (byte_idx, _) in s.char_indices() {
        if count == target_cut {
            cut_byte = Some(byte_idx);
        }
        count += 1;
        if count > max_chars {
            return Some(cut_byte.unwrap_or(s.len()));
        }
    }
    None
}

fn truncate_unicode_safe(s: &str, max_chars: usize) -> Cow<'_, str> {
    if max_chars == 0 {
        return Cow::Borrowed(s);
    }
    let Some(mut cut) = find_cut_byte(s, max_chars) else {
        return Cow::Borrowed(s);
    };
    if !s.is_char_boundary(cut) {
        cut = s.floor_char_boundary(cut);
    }
    if max_chars <= 3 {
        Cow::Borrowed(&s[..cut])
    } else {
        Cow::Owned(format!("{}...", &s[..cut]))
    }
}

#[cfg(test)]
#[path = "../../tests/unit/rtk__line_filter_tests.rs"]
mod tests;
