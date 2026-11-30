use super::*;
use std::sync::Mutex;
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::prelude::*;

static TEST_MUTEX: Mutex<()> = Mutex::new(());

#[tokio::test]
async fn buffer_evicts_oldest_when_full() {
    let _test_lock = TEST_MUTEX.lock().unwrap();
    init(&openproxy_core::config::LoggingConfig::default());
    // Push BUFFER_CAPACITY + 10 entries and snapshot inside the same lock,
    // so only the last BUFFER_CAPACITY survive and sibling tests cannot race.
    let snap = {
        let mut guard = DEBUG_LOG_BUFFER.lock();
        guard.entries.clear();
        guard.next_seq = 1;
        for i in 0..(BUFFER_CAPACITY + 10) {
            guard.push(DebugLogEntry {
                seq: 0,
                timestamp: DateTime::from_timestamp_millis(1_767_225_600_000 + (i as i64 * 1000))
                    .unwrap(),
                level: "WARN",
                target: "test".into(),
                message: format!("entry {i}"),
                request_id: None,
                trace_id: None,
                span_path: None,
            });
        }
        guard.entries.iter().cloned().collect::<Vec<_>>()
    };
    assert_eq!(snap.len(), BUFFER_CAPACITY);
    // The oldest entry should be entry 10 (entries 0-9 were evicted).
    assert!(snap[0].message.contains("entry 10"));
    // The newest should be entry BUFFER_CAPACITY + 9.
    assert!(
        snap[snap.len() - 1]
            .message
            .contains(&format!("entry {}", BUFFER_CAPACITY + 9))
    );
}

#[tokio::test]
async fn snapshot_since_filters_by_seq() {
    let _test_lock = TEST_MUTEX.lock().unwrap();
    init(&openproxy_core::config::LoggingConfig::default());
    let snap = {
        let mut guard = DEBUG_LOG_BUFFER.lock();
        guard.entries.clear();
        guard.next_seq = 1;
        for i in 0..5 {
            guard.push(DebugLogEntry {
                seq: 0,
                timestamp: DateTime::from_timestamp_millis(1_767_225_600_000 + (i as i64 * 1000))
                    .unwrap(),
                level: "INFO",
                target: "test".into(),
                message: format!("entry {i}"),
                request_id: None,
                trace_id: None,
                span_path: None,
            });
        }
        // Take snapshot inside the lock to avoid races.
        guard
            .entries
            .iter()
            .filter(|e| e.seq > 2)
            .cloned()
            .collect::<Vec<_>>()
    };
    // Should return entries with seq > 2, i.e. seq 3, 4, 5.
    assert_eq!(snap.len(), 3);
    assert_eq!(snap[0].seq, 3);
    assert_eq!(snap[2].seq, 5);
}

#[test]
fn test_debug_log_entry_serialization() {
    let entry = DebugLogEntry {
        seq: 42,
        timestamp: chrono::DateTime::from_timestamp_millis(1_700_000_000_000).unwrap(),
        level: "WARN",
        target: "openproxy_pipeline::racing".to_string(),
        message: "race failed".to_string(),
        request_id: None,
        trace_id: None,
        span_path: None,
    };
    let json = serde_json::to_string(&entry).unwrap();
    assert!(json.contains("\"timestamp\":\"2023-11-14T22:13:20Z\""));
    assert!(json.contains("\"level\":\"WARN\""));
    assert!(json.contains("\"seq\":42"));
}

// Exercises the full `tracing::warn!` → `DebugLogLayer::on_event` → buffer
// path, unlike the tests above that push entries directly. A thread-local
// subscriber stands in for `telemetry::init`, which would `try_init` a
// global subscriber and pollute other tests.
//
// Also asserts INFO is NOT captured under the production per-layer
// `LevelFilter::WARN`: dropping that filter would let `RUST_LOG=error`
// silence WARN from the ring buffer.
#[tokio::test]
async fn debug_log_layer_captures_warn_and_error_via_subscriber() {
    let _test_lock = TEST_MUTEX.lock().unwrap();
    init(&openproxy_core::config::LoggingConfig::default());
    // Reset the buffer inside the lock, so entries from earlier tests are absent.
    {
        let mut guard = DEBUG_LOG_BUFFER.lock();
        guard.entries.clear();
        guard.next_seq = 1;
    }
    let before = latest_seq();

    // Thread-local subscriber with the same per-layer `LevelFilter::WARN` as
    // production; the guard uninstalls it on drop, keeping the test hermetic.
    let _guard = tracing_subscriber::registry()
        .with(DebugLogLayer.with_filter(LevelFilter::WARN))
        .set_default();

    tracing::warn!(
        target: "test::bug3",
        key = "warn-event",
        "simulated discovery tick failure",
    );
    tracing::error!(
        target: "test::bug3",
        key = "error-event",
        "simulated hard failure",
    );
    tracing::info!(
        target: "test::bug3",
        key = "info-event",
        "this should be filtered out by LevelFilter::WARN",
    );

    // Only WARN + ERROR should be in the buffer (INFO filtered out).
    let snap = snapshot_since(before)
        .into_iter()
        .filter(|s| s.target == "test::bug3")
        .collect::<Vec<_>>();
    assert_eq!(
        snap.len(),
        2,
        "expected exactly 2 entries (WARN + ERROR), got {snap:?}",
    );
    // Oldest first: WARN precedes ERROR.
    assert_eq!(snap[0].level, "WARN");
    assert_eq!(snap[1].level, "ERROR");
    assert!(snap[0].message.contains("simulated discovery tick failure"));
    assert!(snap[0].message.contains("key=warn-event"));
    assert!(snap[1].message.contains("simulated hard failure"));
    assert!(snap[1].message.contains("key=error-event"));
    assert_eq!(snap[0].target, "test::bug3");
}

#[tokio::test]
async fn debug_log_layer_redacts_secrets() {
    let _test_lock = TEST_MUTEX.lock().unwrap();
    init(&openproxy_core::config::LoggingConfig::default());

    {
        let mut guard = DEBUG_LOG_BUFFER.lock();
        guard.entries.clear();
        guard.next_seq = 1;
    }
    let before = latest_seq();

    let _guard = tracing_subscriber::registry()
        .with(DebugLogLayer.with_filter(LevelFilter::WARN))
        .set_default();

    let secret = "sk-abcdefghij1234567890";
    tracing::error!(
        target: "test::redaction",
        "Error with secret: {}",
        secret
    );
    tracing::warn!(
        target: "test::redaction",
        header = format!("Authorization: Bearer {}", secret),
        "Failed to fetch",
    );

    let snap = snapshot_since(before)
        .into_iter()
        .filter(|s| s.target == "test::redaction")
        .collect::<Vec<_>>();

    assert_eq!(snap.len(), 2);

    // Ensure that the secret itself is NOT in the logs
    assert!(!snap[0].message.contains(secret));
    assert!(!snap[1].message.contains(secret));

    // Ensure that the message was redacted
    assert!(snap[0].message.contains("sk-[REDACTED]"));
    assert!(snap[1].message.contains("Bearer [REDACTED]"));
}
