//! Memory and concurrency regression contracts for `openproxy-adapters`.

use std::time::Duration;

use openproxy_adapters::adapters::gemini::types::GeminiPart;
use openproxy_adapters::{CancellationToken, UpstreamResponse};

#[tokio::test]
async fn cancellation_token_10k_children_no_leak_and_propagates() {
    let parent = CancellationToken::new();
    let (_tx, rx) = tokio::sync::watch::channel::<Option<openproxy_types::CancelReason>>(None);

    // Create and immediately drop 10,000 watch-linked child tokens.
    // Forwarders hold only `Weak<Inner>` + a drop-guard oneshot, so dropped
    // children terminate their forwarder tasks cleanly without retaining `Inner`.
    for i in 0..10_000usize {
        let child = CancellationToken::from_watch_and_token(rx.clone(), &parent);
        drop(child);
        if i % 512 == 0 {
            tokio::task::yield_now().await;
        }
    }
    tokio::task::yield_now().await;

    assert!(!parent.is_cancelled());
    assert_eq!(parent.cancel_count(), 0);

    // Spawn 64 active linked children and verify cancellation propagates to all 64.
    let mut handles = Vec::with_capacity(64);
    for _ in 0..64 {
        let child = CancellationToken::from_watch_and_token(rx.clone(), &parent);
        handles.push(tokio::spawn(async move {
            child.cancelled().await;
            assert!(child.is_cancelled());
        }));
    }

    tokio::task::yield_now().await;
    parent.cancel();
    assert!(parent.is_cancelled());
    assert_eq!(parent.cancel_count(), 1);

    let joined = tokio::time::timeout(Duration::from_secs(2), async move {
        for handle in handles {
            handle.await.expect("waiter task must not panic");
        }
    })
    .await;
    assert!(
        joined.is_ok(),
        "all 64 active child cancellation tokens must wake immediately on parent.cancel()"
    );
}

#[test]
fn upstream_response_and_gemini_part_layout_guards() {
    let cancel_size = std::mem::size_of::<CancellationToken>();
    assert!(
        cancel_size <= 24,
        "CancellationToken grew to {cancel_size} bytes (expected <= 24)"
    );

    let gemini_part_size = std::mem::size_of::<GeminiPart>();
    assert!(
        gemini_part_size <= 128,
        "GeminiPart grew to {gemini_part_size} bytes (expected <= 128 after boxing large fields)"
    );

    let response_size = std::mem::size_of::<UpstreamResponse>();
    assert!(
        response_size <= 384,
        "UpstreamResponse grew to {response_size} bytes (expected <= 384 after boxing BodyDecoding)"
    );
}
