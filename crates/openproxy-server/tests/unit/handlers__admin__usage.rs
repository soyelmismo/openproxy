use super::*;

#[test]
fn test_parse_usage_timestamp_rfc3339() {
    let ts = "2026-06-18T07:00:00Z";
    let parsed = parse_usage_timestamp(ts, "from").unwrap();
    assert_eq!(parsed, "2026-06-18T07:00:00Z");
}

#[test]
fn test_parse_usage_timestamp_sqlite_style() {
    let ts = "2026-06-18 07:00:00";
    let parsed = parse_usage_timestamp(ts, "from").unwrap();
    assert_eq!(parsed, "2026-06-18T07:00:00Z");
}

#[test]
fn test_parse_usage_timestamp_invalid() {
    let ts = "not a timestamp";
    let err = parse_usage_timestamp(ts, "from").unwrap_err();
    match err {
        ApiError(CoreError::Validation(msg)) => {
            assert!(msg.contains("must be an RFC-3339 timestamp"));
            assert!(msg.contains("from"));
        }
        _ => panic!("Expected Validation error, got {err:?}"),
    }
}

#[test]
fn test_resolve_preset_all_time_is_unbounded() {
    assert_eq!(resolve_preset("all_time").unwrap(), None);
    let (from, to) = resolve_query_time_bounds(
        Some("2026-01-01T00:00:00Z".into()),
        Some("2026-02-01T00:00:00Z".into()),
        Some("all_time"),
    )
    .unwrap();
    assert_eq!(from, None);
    assert_eq!(to, None);
}

#[test]
fn test_resolve_preset_custom_preserves_explicit_bounds() {
    assert_eq!(resolve_preset("custom").unwrap(), None);
    let (from, to) = resolve_query_time_bounds(
        Some("2026-01-01T00:00:00Z".into()),
        Some("2026-02-01T00:00:00Z".into()),
        Some("custom"),
    )
    .unwrap();
    assert_eq!(from.as_deref(), Some("2026-01-01T00:00:00Z"));
    assert_eq!(to.as_deref(), Some("2026-02-01T00:00:00Z"));
}

#[test]
fn test_resolve_preset_unknown_lists_all_time() {
    let err = resolve_preset("bogus").unwrap_err();
    match err {
        ApiError(CoreError::Validation(msg)) => {
            assert!(msg.contains("all_time"), "unexpected message: {msg}");
        }
        _ => panic!("Expected Validation error, got {err:?}"),
    }
}
