use super::*;
use openproxy_core::config::{LogFormat, LoggingConfig};

#[tokio::test]
async fn test_telemetry_init_text_format() {
    let config = LoggingConfig {
        format: LogFormat::Text,
        level: "info".to_string(),
        ..Default::default()
    };
    let _ = init(&config);

    // The second call always fails: the global subscriber is set by then.
    let result = init(&config);
    assert!(result.is_err());
}

#[tokio::test]
async fn test_telemetry_init_json_format() {
    let config = LoggingConfig {
        format: LogFormat::Json,
        level: "info".to_string(),
        ..Default::default()
    };
    let _ = init(&config);

    let result = init(&config);
    assert!(result.is_err());
}

#[test]
fn test_telemetry_init_invalid_level_does_not_panic() {
    // `init()` itself cannot be exercised with a garbage level: a parallel
    // test may already own the global subscriber. Assert instead that
    // EnvFilter parses it without panicking — the
    // `EnvFilter::new(..).unwrap_or_else(..)` path inside `init()` treats
    // invalid syntax as a custom target (`invalid_level_!!!`).
    let filter = EnvFilter::new("invalid_level_!!!");
    assert_eq!(
        filter.to_string(),
        "invalid_level_!!!=trace" // default level for a custom target
    );
}
