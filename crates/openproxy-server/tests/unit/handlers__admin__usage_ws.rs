use super::*;

#[test]
fn test_is_allowed_origin() {
    assert!(is_allowed_origin("http://example.com", "example.com"));
    assert!(is_allowed_origin("https://example.com", "example.com"));
    assert!(is_allowed_origin(
        "http://example.com:8080",
        "example.com:8080"
    ));
    assert!(!is_allowed_origin("http://malicious.com", "example.com"));
    // Audit H-17: loopback origins are only for loopback deployments —
    // a public Host must not accept a localhost origin (any port), or a
    // malicious local process would clear the CSWSH gate.
    assert!(!is_allowed_origin("http://localhost:3000", "example.com"));
    assert!(!is_allowed_origin("http://127.0.0.1:8000", "example.com"));
    // Local development (dashboard on localhost) keeps working.
    assert!(is_allowed_origin("http://localhost:3000", "localhost:8787"));
    assert!(is_allowed_origin("http://127.0.0.1:8000", "127.0.0.1:8787"));
    assert!(is_allowed_origin("http://[::1]:3000", "[::1]:8787"));
    assert!(is_allowed_origin("http://[::1]:3000", "localhost:8787"));
    assert!(!is_allowed_origin("http://[::1]:3000", "example.com"));
    assert!(!is_allowed_origin("http://localhost:3000", ""));
    assert!(!is_allowed_origin("localhost:3000", "localhost:8787"));
    assert!(!is_allowed_origin("http://example.com", ""));
}

#[test]
fn test_client_ws_message_deserializes_cursor_and_since_id() {
    let with_since_id: ClientWsMessage =
        serde_json::from_str(r#"{"type":"subscribe","since_id":42}"#).unwrap();
    assert_eq!(with_since_id.msg_type, "subscribe");
    assert_eq!(with_since_id.since_id, Some(42));

    let with_cursor: ClientWsMessage =
        serde_json::from_str(r#"{"type":"subscribe","cursor":99}"#).unwrap();
    assert_eq!(with_cursor.msg_type, "subscribe");
    assert_eq!(with_cursor.since_id, Some(99));

    let without_cursor: ClientWsMessage = serde_json::from_str(r#"{"type":"ping"}"#).unwrap();
    assert_eq!(without_cursor.msg_type, "ping");
    assert_eq!(without_cursor.since_id, None);
}
