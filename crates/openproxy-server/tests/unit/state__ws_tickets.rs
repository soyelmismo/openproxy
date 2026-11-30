use super::*;

#[test]
fn ticket_is_single_use() {
    let store = WsTicketStore::new();
    let key = ApiKeyId(7);
    let t = store.issue(key).expect("issue");
    assert_eq!(t.len(), TICKET_LEN);
    assert_eq!(store.consume(&t), Some(key));
    assert_eq!(store.consume(&t), None, "second use must fail");
}

#[test]
fn unknown_ticket_is_rejected() {
    let store = WsTicketStore::new();
    assert_eq!(store.consume("nope"), None);
    assert_eq!(store.consume(""), None);
}

#[test]
fn tickets_are_unique_and_bound_to_their_key() {
    let store = WsTicketStore::new();
    let a = store.issue(ApiKeyId(1)).unwrap();
    let b = store.issue(ApiKeyId(2)).unwrap();
    assert_ne!(a, b);
    assert_eq!(store.len(), 2);
    assert_eq!(store.consume(&b), Some(ApiKeyId(2)));
    assert_eq!(store.consume(&a), Some(ApiKeyId(1)));
    assert!(store.is_empty());
}

#[test]
fn saturation_fails_closed() {
    let store = WsTicketStore::new();
    for _ in 0..WsTicketStore::MAX_OUTSTANDING {
        assert!(store.issue(ApiKeyId(1)).is_some());
    }
    assert!(store.issue(ApiKeyId(1)).is_none());
}

#[test]
fn test_issue_pruning_throttled() {
    let store = WsTicketStore::new();
    let key = ApiKeyId(42);
    // Insert an expired ticket
    store.tickets.insert(
        "expired_ticket".to_string(),
        Ticket {
            key_id: key,
            expires_at: Instant::now()
                .checked_sub(Duration::from_secs(1))
                .expect("valid sub"),
        },
    );
    // Store just initialized, last_prune_ms is now. issue() without reaching MAX_OUTSTANDING
    // should NOT prune immediately because 15s have not elapsed.
    assert!(store.issue(key).is_some());
    assert!(store.tickets.contains_key("expired_ticket"));

    // Reset last_prune_secs to 0 to simulate 15s elapsed
    store.last_prune_secs.store(0, Ordering::Relaxed);
    assert!(store.issue(key).is_some());
    // Now expired ticket should have been pruned
    assert!(!store.tickets.contains_key("expired_ticket"));
}
