use super::*;

fn entry_with_message(message: &str) -> Arc<DebugLogEntry> {
    let entry = DebugLogEntry {
        seq: 1,
        timestamp: chrono::Utc::now(),
        level: "WARN",
        target: "test".to_string(),
        message: message.to_string(),
        request_id: None,
        trace_id: None,
        span_path: None,
    };
    Arc::new(entry)
}

/// Audit H-12: the file writer must rotate on SIZE, not only on the 12 h
/// tick — previously a warn loop could grow debug.log without bound (the
/// only bound was time), filling the disk SQLite shares.
#[tokio::test]
async fn debug_log_rotates_when_the_size_cap_is_reached() {
    let dir = openproxy_db::testing::TempDir::new("debug-log-cap").expect("mkdir");
    let path = dir.join("debug.log");
    let (tx, rx) = mpsc::channel::<Arc<DebugLogEntry>>(100);

    // Tiny cap: each JSON line is ~150 bytes, so a 600-byte cap forces a
    // rotation every few entries.
    let task = spawn_file_logger_task(path.clone(), rx, 600);

    let big = "x".repeat(120);
    // Send entries spaced out so the writer drains them in small
    // batches: the rotation must then keep the file pinned near the cap
    // instead of growing with every entry (the pre-fix behavior grew
    // without bound until the 12 h tick).
    for _ in 0..40 {
        let _ = tx.send(entry_with_message(&big)).await;
        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
    }
    drop(tx);
    task.await.expect("logger task finishes");

    let metadata = std::fs::metadata(&path).expect("log exists");
    // One in-flight batch (~300 B) of slack past the 600 B cap.
    assert!(
        metadata.len() <= 600 + 350,
        "file size {} must stay near the size cap",
        metadata.len()
    );
    assert!(
        metadata.len() > 0,
        "entries are still written up to the cap"
    );
}

/// Audit H-12: the writer honours the opt-out — but that path lives in
/// `init`, which is guarded by the config flag; pinned indirectly here by
/// asserting the config defaults the telemetry layer receives.
#[test]
fn logging_config_defaults_keep_the_file_enabled_with_a_cap() {
    let cfg = openproxy_core::config::LoggingConfig::default();
    assert!(cfg.debug_log_enabled);
    assert_eq!(cfg.debug_log_max_bytes, 64 * 1024 * 1024);
    // And the serde surface accepts the new keys (the TOML layer uses
    // the same derive).
    let parsed: openproxy_core::config::LoggingConfig = serde_json::from_value(
        serde_json::json!({"format": "json", "level": "info", "debug_log_enabled": false, "debug_log_max_bytes": 1048576}),
    )
    .expect("serde parse");
    assert!(!parsed.debug_log_enabled);
    assert_eq!(parsed.debug_log_max_bytes, 1_048_576);
    // Omitted keys fall back to the defaults (backward compatibility).
    let legacy: openproxy_core::config::LoggingConfig =
        serde_json::from_value(serde_json::json!({"format": "text", "level": "warn"}))
            .expect("legacy parse");
    assert!(legacy.debug_log_enabled);
    assert_eq!(legacy.debug_log_max_bytes, 64 * 1024 * 1024);
}
