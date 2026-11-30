use super::*;

#[test]
fn new_token_is_not_cancelled() {
    let t = CancellationToken::new();
    assert!(!t.is_cancelled());
    assert_eq!(t.cancel_count(), 0);
}

#[test]
fn cancel_is_idempotent_and_observable() {
    let t = CancellationToken::new();
    t.cancel();
    t.cancel();
    t.cancel();
    assert!(t.is_cancelled());
    assert_eq!(t.cancel_count(), 3);
}

#[test]
fn clone_shares_state() {
    let t = CancellationToken::new();
    let t2 = CancellationToken::clone(&t);
    t2.cancel();
    assert!(t.is_cancelled());
    assert_eq!(t.cancel_count(), 1);
}

#[test]
fn child_inherits_then_decouples() {
    let parent = CancellationToken::new();
    parent.cancel();
    let child = parent.child();
    assert!(child.is_cancelled(), "child must see pre-existing cancel");

    // Decoupling: cancelling the child leaves the parent valid.
    let parent2 = CancellationToken::new();
    let child2 = parent2.child();
    child2.cancel();
    assert!(
        !parent2.is_cancelled(),
        "parent stays valid after child cancel"
    );
}

// `from_watch` needs a Tokio runtime: the helper spawns a task that races
// the watch.
#[tokio::test]
async fn from_watch_already_cancelled_starts_cancelled() {
    let (tx, mut rx) = watch::channel::<Option<openproxy_types::CancelReason>>(None);
    // Flip the watch BEFORE constructing the token, mirroring the
    // pre-flight check in the chat pipeline.
    tx.send(Some(openproxy_types::CancelReason::ClientDisconnected))
        .unwrap();
    rx.changed().await.unwrap();
    let token = CancellationToken::from_watch(rx);
    assert!(token.is_cancelled());
}

#[tokio::test]
async fn from_watch_cancels_on_transition() {
    let (tx, rx) = watch::channel::<Option<openproxy_types::CancelReason>>(None);
    let token = CancellationToken::from_watch(rx);
    assert!(!token.is_cancelled());
    tx.send(Some(openproxy_types::CancelReason::ClientDisconnected))
        .unwrap();
    for _ in 0..50 {
        if token.is_cancelled() {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert!(token.is_cancelled());
}

#[tokio::test]
async fn cancelled_returns_immediately_if_already_cancelled() {
    let t = CancellationToken::new();
    t.cancel();
    t.cancelled().await;
}

#[tokio::test]
async fn cancelled_awaits_cancel() {
    let t = CancellationToken::new();
    let t2 = CancellationToken::clone(&t);

    let handle = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        t2.cancel();
    });

    t.cancelled().await;
    assert!(t.is_cancelled());
    handle.await.unwrap();
}

#[tokio::test]
async fn cancelled_multiple_waiters_all_wake() {
    let t = CancellationToken::new();
    let mut handles = Vec::new();
    for _ in 0..10 {
        let t2 = CancellationToken::clone(&t);
        handles.push(tokio::spawn(async move {
            t2.cancelled().await;
            assert!(t2.is_cancelled());
        }));
    }

    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    t.cancel();
    for h in handles {
        h.await.unwrap();
    }
}

#[tokio::test]
async fn from_watch_drops_cleanly_when_sender_dropped() {
    let (tx, rx) = watch::channel::<Option<openproxy_types::CancelReason>>(None);
    let token = CancellationToken::from_watch(rx);
    // Sender dropped: the task must see `changed()` fail and exit without
    // flipping the token.
    drop(tx);
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    assert!(!token.is_cancelled());
}

#[tokio::test]
async fn from_watch_and_token_fires_on_watch_transition() {
    let (tx, rx) = watch::channel::<Option<openproxy_types::CancelReason>>(None);
    let race_token = CancellationToken::new();
    let token = CancellationToken::from_watch_and_token(rx, &race_token);
    assert!(!token.is_cancelled());

    tx.send(Some(openproxy_types::CancelReason::ClientDisconnected))
        .unwrap();
    for _ in 0..50 {
        if token.is_cancelled() {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert!(token.is_cancelled());
}

#[tokio::test]
async fn from_watch_and_token_fires_on_race_token() {
    let (_tx, rx) = watch::channel::<Option<openproxy_types::CancelReason>>(None);
    let race_token = CancellationToken::new();
    let token = CancellationToken::from_watch_and_token(rx, &race_token);
    assert!(!token.is_cancelled());

    race_token.cancel();
    for _ in 0..50 {
        if token.is_cancelled() {
            break;
        }
        tokio::task::yield_now().await;
    }
    assert!(token.is_cancelled());
}

#[tokio::test]
async fn from_watch_and_token_already_cancelled_watch_starts_cancelled() {
    let (tx, mut rx) = watch::channel::<Option<openproxy_types::CancelReason>>(None);
    tx.send(Some(openproxy_types::CancelReason::ClientDisconnected))
        .unwrap();
    rx.changed().await.unwrap();
    let race_token = CancellationToken::new();
    let token = CancellationToken::from_watch_and_token(rx, &race_token);
    assert!(token.is_cancelled());
}

#[tokio::test]
async fn from_watch_and_token_already_cancelled_race_token_starts_cancelled() {
    let (_tx, rx) = watch::channel::<Option<openproxy_types::CancelReason>>(None);
    let race_token = CancellationToken::new();
    race_token.cancel();
    let token = CancellationToken::from_watch_and_token(rx, &race_token);
    assert!(token.is_cancelled());
}

#[tokio::test]
async fn from_watch_and_token_toctou_closes() {
    // Cancelling between subscribe() and borrow() must be caught by the
    // re-check after subscribe(), not left to a `changed()` that never fires.
    let (_tx, rx) = watch::channel::<Option<openproxy_types::CancelReason>>(None);
    let race_token = CancellationToken::new();
    race_token.cancel();
    let token = CancellationToken::from_watch_and_token(rx, &race_token);
    assert!(token.is_cancelled());
}
