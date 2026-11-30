use super::*;

#[test]
fn test_git_status_detection() {
    let text = "On branch main\nChanges not staged for commit:\n\tmodified: foo.rs\n";
    let d = detect(text);
    assert_eq!(d.id, "git-status");
    assert!(d.confidence > 0.7);
}

#[test]
fn test_cargo_test_detection() {
    let text = "running 5 tests\ntest utils::test_parse ... ok\ntest result: ok\n";
    let d = detect(text);
    assert_eq!(d.id, "cargo-test");
}

#[test]
fn test_error_stacktrace_detection() {
    let text = "thread 'main' panicked at src/main.rs:42:\nsomething went wrong\n";
    let d = detect(text);
    assert_eq!(d.id, "error-stacktrace");
}

#[test]
fn test_unknown_returns_with_low_confidence() {
    let text = "Some random output\n";
    let d = detect(text);
    assert_eq!(d.id, "unknown");
    assert!(d.confidence < 0.5);
}

#[test]
fn test_extract_command_git() {
    let text = "$ git status\nOn branch main\n";
    assert_eq!(extract_command(text), Some("git status".into()));
}

#[test]
fn test_extract_command_known_prefixes() {
    assert_eq!(
        extract_command("cargo test --lib"),
        Some("cargo test --lib".into())
    );
    assert_eq!(
        extract_command("  $ npm install express"),
        Some("npm install express".into())
    );
    assert_eq!(
        extract_command("kubectl get pods"),
        Some("kubectl get pods".into())
    );
    assert_eq!(extract_command("docker ps -a"), Some("docker ps -a".into()));
}

#[test]
fn test_extract_command_unknown_and_empty() {
    assert_eq!(extract_command("echo hello world"), None);
    assert_eq!(extract_command(""), None);
    assert_eq!(extract_command("\n\n\n\n"), None);
}

#[test]
fn test_detector_git_diff() {
    let text = "$ git diff\ndiff --git a/src/main.rs b/src/main.rs\n@@ -1,3 +1,3 @@\n";
    let d = detect(text);
    assert_eq!(d.id, "git-diff");
    assert_eq!(d.confidence, 0.95);
}

#[test]
fn test_detector_docker_ps() {
    let text = "CONTAINER ID   IMAGE     COMMAND   CREATED\n123456789abc   ubuntu    \"bash\"    2 hours ago\n";
    let d = detect(text);
    assert_eq!(d.id, "docker-ps");
    assert_eq!(d.confidence, 0.70);
}

#[test]
fn test_detector_npm_test() {
    let text = "$ npm test\nPASS src/index.test.ts\nTest Suites: 1 passed, 1 total\nTests: 2 passed, 2 total\n";
    let d = detect(text);
    assert_eq!(d.id, "npm-test");
    assert_eq!(d.confidence, 0.95);
}

#[test]
fn test_detector_generic_error() {
    let text = "Something failed\nerror: process exited with code 1\n";
    let d = detect(text);
    assert_eq!(d.id, "generic-error");
    assert_eq!(d.confidence, 0.30);
}

#[test]
fn test_detector_git_log() {
    let text = "$ git log\ncommit 0123456789abcdef0123456789abcdef01234567\nAuthor: Scout <scout@example.com>\nDate:   Mon Jan 1 00:00:00 2024\n";
    let d = detect(text);
    assert_eq!(d.id, "git-log");
    assert_eq!(d.confidence, 0.95);
}
