//! Cancellation primitives.
//!
//! `CancellationToken` is a tiny, `Clone`-able, atomically-flippable flag the
//! client races against the I/O future at every phase boundary and inside long
//! phases (e.g. the body read). Hand-rolled rather than
//! `tokio_util::sync::CancellationToken` so this module adds no dependency.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use tokio::sync::{oneshot, watch};

/// A cloneable, thread-safe cancel signal.
///
/// Cheap to clone (one `Arc` clone). `cancel()` is idempotent. `cancel_count`
/// counts every `cancel()` call and is observable for metrics and tests.
#[derive(Clone)]
pub struct CancellationToken {
    inner: Arc<Inner>,
}

struct Inner {
    flag: AtomicBool,
    cancel_count: AtomicUsize,
    // How many observers saw the flag.
    observe_count: AtomicUsize,
    // Async notification channel. Value transitions false -> true once.
    cancel_tx: watch::Sender<bool>,
    // Dropped when the last strong `CancellationToken` clone drops, waking any
    // watch forwarder task immediately so it never leaks.
    _forwarder_guard: Option<oneshot::Sender<()>>,
}

impl Inner {
    fn cancel(&self) {
        self.flag.store(true, Ordering::SeqCst);
        self.cancel_count.fetch_add(1, Ordering::SeqCst);
        let _ = self.cancel_tx.send(true);
    }
}

impl Default for CancellationToken {
    fn default() -> Self {
        Self::new()
    }
}

impl CancellationToken {
    /// Create a fresh, un-cancelled token.
    pub fn new() -> Self {
        Self::new_with_guard(None)
    }

    fn new_with_guard(forwarder_guard: Option<oneshot::Sender<()>>) -> Self {
        let (cancel_tx, _rx) = watch::channel(false);
        Self {
            inner: Arc::new(Inner {
                flag: AtomicBool::new(false),
                cancel_count: AtomicUsize::new(0),
                observe_count: AtomicUsize::new(0),
                cancel_tx,
                _forwarder_guard: forwarder_guard,
            }),
        }
    }

    /// Signal cancellation. Idempotent, never blocks.
    pub fn cancel(&self) {
        self.inner.cancel();
    }

    /// Async wait for cancellation: returns at once if already cancelled,
    /// otherwise suspends until `cancel()`. One `subscribe()` + one `Arc` clone.
    pub async fn cancelled(&self) {
        if self.is_cancelled() {
            return;
        }
        let mut rx = self.inner.cancel_tx.subscribe();
        if *rx.borrow_and_update() {
            return;
        }
        // `changed()` errors once the sender is dropped: that means the token
        // is being torn down, so treat it as cancellation.
        while rx.changed().await.is_ok() {
            if *rx.borrow() {
                return;
            }
        }
    }

    /// A `watch::Receiver` over the internal cancel notification, for polling
    /// `changed()` in hot loops without a new subscription per iteration.
    pub fn subscribe(&self) -> watch::Receiver<bool> {
        self.inner.cancel_tx.subscribe()
    }

    /// Non-blocking peek.
    pub fn is_cancelled(&self) -> bool {
        let was = self.inner.flag.load(Ordering::SeqCst);
        if was {
            self.inner.observe_count.fetch_add(1, Ordering::SeqCst);
        }
        was
    }

    /// Create a child token cancelled if EITHER the parent or the child is
    /// cancelled. The child snapshots the parent's state on `child()` and
    /// cancelling the child never cancels the parent.
    pub fn child(&self) -> Self {
        let child = Self::new();
        if self.is_cancelled() {
            child.cancel();
        }
        child
    }

    /// Total `cancel()` calls observed across all clones, for tests and metrics.
    pub fn cancel_count(&self) -> usize {
        self.inner.cancel_count.load(Ordering::SeqCst)
    }

    /// Number of times `is_cancelled()` returned `true` for this token or a
    /// clone sharing the same `Arc`, so a test can assert the client consulted
    /// the token.
    pub fn observe_count(&self) -> usize {
        self.inner.observe_count.load(Ordering::SeqCst)
    }

    /// A token mirroring a `watch::Receiver<Option<CancelReason>>`: it flips to
    /// cancelled the first time the watch value becomes `Some`, and stays
    /// cancelled. A background task drives the flip.
    pub fn from_watch(mut rx: watch::Receiver<Option<openproxy_types::CancelReason>>) -> Self {
        if rx.borrow_and_update().is_some() {
            let token = Self::new();
            token.cancel();
            return token;
        }
        let (guard_tx, mut guard_rx) = oneshot::channel();
        let token = Self::new_with_guard(Some(guard_tx));
        let weak: Weak<Inner> = Arc::downgrade(&token.inner);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = &mut guard_rx => return,
                    res = rx.changed() => {
                        // `changed()` errors once the sender is dropped: treat that as a
                        // no-op, the upstream call finishes or hits its own deadline.
                        if res.is_err() {
                            return;
                        }
                        let Some(inner) = weak.upgrade() else {
                            return;
                        };
                        if rx.borrow().is_some() {
                            inner.cancel();
                            return;
                        }
                    }
                }
            }
        });
        token
    }

    fn is_initially_cancelled(
        rx: &mut watch::Receiver<Option<openproxy_types::CancelReason>>,
        race_token: &CancellationToken,
    ) -> bool {
        rx.borrow_and_update().is_some() || race_token.is_cancelled()
    }

    fn spawn_cancel_forwarder(
        mut rx: watch::Receiver<Option<openproxy_types::CancelReason>>,
        mut cancel_rx: watch::Receiver<bool>,
        weak: Weak<Inner>,
        mut guard_rx: oneshot::Receiver<()>,
    ) {
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = &mut guard_rx => return,
                    res = rx.changed() => {
                        if res.is_err() || rx.borrow().is_some() {
                            if let Some(inner) = weak.upgrade() {
                                inner.cancel();
                            }
                            return;
                        }
                    }
                    res = cancel_rx.changed() => {
                        if res.is_err() || *cancel_rx.borrow() {
                            if let Some(inner) = weak.upgrade() {
                                inner.cancel();
                            }
                            return;
                        }
                    }
                }
            }
        });
    }

    /// A token that cancels when EITHER the `watch::Receiver<Option<CancelReason>>`
    /// yields `Some` OR the `race_token` is cancelled.
    ///
    /// For race lanes: the lane's upstream call ends on client disconnect or
    /// when the race is lost, so losers drop their HTTP connection at the
    /// transport level and upstream token generation stops immediately.
    pub fn from_watch_and_token(
        mut rx: watch::Receiver<Option<openproxy_types::CancelReason>>,
        race_token: &CancellationToken,
    ) -> Self {
        if Self::is_initially_cancelled(&mut rx, race_token) {
            let token = Self::new();
            token.cancel();
            return token;
        }
        let cancel_rx = race_token.inner.cancel_tx.subscribe();
        // TOCTOU: a cancel landing between `is_initially_cancelled` and
        // `subscribe()` leaves `borrow()` already true, and `changed()` never
        // fires for the current value. Re-check explicitly.
        if *cancel_rx.borrow() {
            let token = Self::new();
            token.cancel();
            return token;
        }
        let (guard_tx, guard_rx) = oneshot::channel();
        let token = Self::new_with_guard(Some(guard_tx));
        let weak = Arc::downgrade(&token.inner);
        Self::spawn_cancel_forwarder(rx, cancel_rx, weak, guard_rx);
        token
    }
}

impl std::fmt::Debug for CancellationToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CancellationToken")
            .field("cancelled", &self.is_cancelled())
            .field("cancel_count", &self.cancel_count())
            .finish()
    }
}

#[cfg(test)]
#[path = "../../tests/unit/upstream__cancel.rs"]
mod tests;
