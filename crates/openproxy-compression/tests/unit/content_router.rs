use super::*;
use serde_json::Value;

// detect() tests

#[test]
fn test_detect_json_array() {
    let mut items = Vec::new();
    for i in 1..=5 {
        items.push(serde_json::json!({ "a": i }));
    }
    let content = serde_json::to_string(&Value::Array(items)).unwrap();
    assert_eq!(detect(&content), ContentType::JsonArray);
}

#[test]
fn test_detect_json_array_requires_min_items() {
    // 4 items: below the JSON_ARRAY_MIN_ITEMS=5 floor.
    let items: Vec<Value> = (1..=4).map(|i| serde_json::json!({ "a": i })).collect();
    let content = serde_json::to_string(&Value::Array(items)).unwrap();
    assert_eq!(detect(&content), ContentType::PlainText);
}

#[test]
fn test_detect_git_diff() {
    let content = "diff --git a/foo b/foo\n\
index abc..def 100644\n\
--- a/foo\n\
+++ b/foo\n\
@@ -1,3 +1,3 @@\n\
 ctx\n\
-old\n\
+new\n";
    assert_eq!(detect(content), ContentType::GitDiff);
}

#[test]
fn test_detect_git_diff_hunk_only() {
    // No `diff --git` line, but a valid `@@ -a,b +c,d @@` hunk header.
    let content = "@@ -10,5 +10,7 @@\n\
 context\n\
-old\n\
+new\n";
    assert_eq!(detect(content), ContentType::GitDiff);
}

#[test]
fn test_detect_build_output_pytest() {
    // Pytest session banner (1 pattern) + 5+ FAILED lines (generic, 2nd
    // pattern) = ≥2 patterns → BuildOutput.
    let mut lines: Vec<String> = Vec::new();
    lines.push(
        "========================= test session starts =========================".to_string(),
    );
    for i in 1..=5 {
        lines.push(format!("test_module.py::test_{i} PASSED [ 50%]"));
    }
    for i in 6..=10 {
        lines.push(format!("test_module.py::test_{i} FAILED [ 50%]"));
    }
    lines.push(
        "========================= short test summary info =========================".to_string(),
    );
    for i in 6..=10 {
        lines.push(format!("FAILED test_module.py::test_{i}"));
    }
    let content = lines.join("\n");
    assert_eq!(detect(&content), ContentType::BuildOutput);
}

#[test]
fn test_detect_build_output_cargo() {
    // `running 10 tests` (cargo pattern) + 5+ FAILED lines (generic) =
    // ≥2 patterns → BuildOutput.
    let mut lines: Vec<String> = Vec::new();
    lines.push("running 10 tests".to_string());
    for i in 1..=5 {
        lines.push(format!("test test_{i} ... ok"));
    }
    for i in 6..=10 {
        lines.push(format!("test test_{i} ... FAILED"));
    }
    lines.push("test result: FAILED. 5 passed; 5 failed; 0 ignored; 0 measured".to_string());
    let content = lines.join("\n");
    assert_eq!(detect(&content), ContentType::BuildOutput);
}

#[test]
fn test_detect_search_results() {
    // 4 lines matching `^path:line:` (≥3 required).
    let content = "src/main.rs:42:fn main() {\n\
src/main.rs:43:    println!(\"hello\");\n\
src/utils.rs:10:pub fn helper() {\n\
src/utils.rs:25:    let x = 5;\n";
    assert_eq!(detect(content), ContentType::SearchResults);
}

#[test]
fn test_detect_plain_text() {
    let content = "Hello world. This is a plain text message. It has no special structure.";
    assert_eq!(detect(content), ContentType::PlainText);
}

#[test]
fn test_detect_empty_string_is_plain_text() {
    assert_eq!(detect(""), ContentType::PlainText);
}

#[test]
fn test_detect_tabular() {
    let csv_content = "name, age, city\nAlice, 30, New York\nBob, 25, London";
    assert_eq!(detect(csv_content), ContentType::Tabular);

    let markdown_content = "| header 1 | header 2 |\n|---|---|\n| val 1 | val 2 |";
    assert_eq!(detect(markdown_content), ContentType::Tabular);
}

// route_content() tests

#[test]
fn test_route_json_array() {
    let mut items = Vec::new();
    for i in 1..=10 {
        items.push(serde_json::json!({
            "id": i,
            "name": format!("user{}", i),
            "status": "ok",
        }));
    }
    let content = serde_json::to_string(&Value::Array(items)).unwrap();
    let result = route_content(&content);
    let (compressed, technique) = result.expect("should route to smart_crusher");
    assert!(
        technique == smart_crusher::LOSSLESS_TECHNIQUE
            || technique == smart_crusher::LOSSY_TECHNIQUE,
        "unexpected technique: {technique}"
    );
    assert!(compressed.len() < content.len());
    assert!(
        compressed.starts_with("#schema:") || compressed.starts_with("[#crushed:"),
        "unexpected compressed output: {compressed}"
    );
}

#[test]
fn test_route_git_diff() {
    let mut lines: Vec<String> = vec![
        "diff --git a/foo.rs b/foo.rs".to_string(),
        "index abc..def 100644".to_string(),
        "--- a/foo.rs".to_string(),
        "+++ b/foo.rs".to_string(),
    ];
    for h in 0..5u32 {
        let base = (h * 10 + 1) as usize;
        lines.push(format!("@@ -{base},8 +{base},8 @@"));
        for c in 0..3u32 {
            lines.push(format!(" context_{h}_{c}"));
        }
        lines.push(format!("-old_line_{h}"));
        lines.push(format!("+new_line_{h}"));
        for c in 0..3u32 {
            lines.push(format!(" context_{}_{}", h, c + 3));
        }
    }
    let content = lines.join("\n");
    assert!(
        content.lines().count() >= 30,
        "test diff should have ≥30 lines, got {}",
        content.lines().count()
    );
    let result = route_content(&content);
    let (compressed, technique) = result.expect("should route to diff_compressor");
    assert_eq!(technique, diff_compressor::TECHNIQUE);
    assert!(compressed.len() < content.len());
    assert!(
        compressed.starts_with("[#diff_compressed:"),
        "unexpected compressed output: {compressed}"
    );
}

#[test]
fn test_route_build_output() {
    // 32-line pytest output: 1 banner + 25 PASSED + 5 FAILED + 1 summary,
    // over the MIN_LOG_LINES=30 floor.
    let mut lines: Vec<String> = Vec::new();
    lines.push(
        "========================= test session starts =========================".to_string(),
    );
    for i in 0..25 {
        lines.push(format!("test_module.py::test_{i} PASSED [ 50%]"));
    }
    for i in 0..5 {
        lines.push(format!("test_module.py::test_{i} FAILED [ 50%]"));
    }
    lines.push(
        "========================= 5 failed, 25 passed in 5.0s ========================="
            .to_string(),
    );
    assert_eq!(lines.len(), 32);
    let content = lines.join("\n");
    let result = route_content(&content);
    let (compressed, technique) = result.expect("should route to log_compressor");
    assert_eq!(technique, log_compressor::TECHNIQUE);
    assert!(compressed.len() < content.len());
    assert!(
        compressed.contains("[#log_compressed:"),
        "unexpected compressed output: {compressed}"
    );
}

#[test]
fn test_route_plain_text_returns_none() {
    let content = "Hello world. This is a plain text message. It has no special structure.";
    assert_eq!(
        route_content(content),
        None,
        "plain text should not be compressed"
    );
}

#[test]
fn test_route_source_code_returns_none() {
    // Source-code shape with no source compressor.
    let content = "use std::io;\n\
fn main() {\n\
    println!(\"hello\");\n\
}\n\
fn helper() {}\n";
    assert_eq!(detect(content), ContentType::SourceCode);
    assert_eq!(route_content(content), None);
}

#[test]
fn test_route_search_results_returns_none() {
    // Search-results shape with no search compressor.
    let content = "src/main.rs:42:fn main() {\n\
src/main.rs:43:    println!(\"hello\");\n\
src/utils.rs:10:pub fn helper() {\n";
    assert_eq!(detect(content), ContentType::SearchResults);
    assert_eq!(route_content(content), None);
}
