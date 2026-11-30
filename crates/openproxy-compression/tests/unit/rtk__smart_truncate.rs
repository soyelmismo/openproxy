use super::*;

/// Helper: compile a single priority pattern for tests (mirrors the
/// production default `TruncateConfig::default().priority_patterns`).
fn default_priority() -> Box<[regex::Regex]> {
    static RE: std::sync::LazyLock<Box<[regex::Regex]>> = std::sync::LazyLock::new(|| {
        vec![regex::Regex::new(r"(?i)(error|failed|exception|traceback|FAIL|panic|✖|✗)").unwrap()]
            .into_boxed_slice()
    });
    RE.clone()
}

#[test]
fn test_no_truncation_when_under_limit() {
    let text = "a\nb\nc\n";
    let config = CompiledTruncateConfig {
        max_lines: 10,
        head_lines: 20,
        tail_lines: 20,
        priority_patterns: default_priority(),
    };
    let (result, truncated, _) = smart_truncate(text, &config);
    assert!(!truncated);
    assert_eq!(result, text);
}

#[test]
fn test_truncation_preserves_head_tail() {
    let text: Vec<String> = (0..100).map(|i| format!("line {i}")).collect();
    let text = text.join("\n");
    let config = CompiledTruncateConfig {
        max_lines: 20,
        head_lines: 5,
        tail_lines: 5,
        priority_patterns: default_priority(),
    };
    let (result, truncated, dropped) = smart_truncate(&text, &config);
    assert!(truncated);
    assert!(dropped > 0);
    assert!(result.starts_with("line 0\nline 1\n"));
    assert!(result.ends_with("line 98\nline 99"));
    assert!(result.contains("[rtk:truncated"));
}

#[test]
fn test_truncation_preserves_priority_middle_lines() {
    let mut lines = Vec::new();
    for i in 0..50 {
        if i == 25 {
            lines.push("ERROR: unexpected failure in core loop".to_string());
        } else {
            lines.push(format!("normal output line {i}"));
        }
    }
    let text = lines.join("\n");
    let config = CompiledTruncateConfig {
        max_lines: 10,
        head_lines: 3,
        tail_lines: 3,
        priority_patterns: default_priority(),
    };
    let (result, truncated, dropped) = smart_truncate(&text, &config);
    assert!(truncated);
    assert!(dropped > 0);
    assert!(result.contains("ERROR: unexpected failure in core loop"));
}
