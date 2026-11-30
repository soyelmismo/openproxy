//! TCP-level client-disconnect detection for axum 0.7.
//!
//! The chat handler used to drive `PipelineRequest::client_disconnected` from a
//! time-based watchdog (sleep `total_ms`, then flip). That only duplicated what
//! the upstream `total` budget already did: a client that RSTs 200ms after
//! sending the body still burned the full budget.
//!
//! [`client_disconnect_middleware`] wires a real per-request cancel watch: it
//! mints a `watch::channel(false)`, stashes the receiver in the request
//! extensions under [`CANCEL_WATCH_KEY`], and wraps the *response* body in
//! [`DisconnectBody`]. When hyper's write into a half-closed socket fails,
//! `poll_frame` errors and the wrapper fires the watch (idempotently), so the
//! pipeline aborts upstream work on its next checkpoint.
//!
//! Trade-offs:
//! - The *request* body is not wrapped: axum extractors fully consume it before
//!   the handler runs, so a mid-upload disconnect aborts the request naturally
//!   with no upstream work to waste. Wrapping it caused false-positive cancels.
//! - Route-scoped to `/v1/chat/completions`; the admin surface and the
//!   `/v1/health` probe need no TCP-cancel tracking.
//!
//! Public surface: [`CANCEL_WATCH_KEY`], [`client_disconnect_middleware`],
//! [`DisconnectBody`] (re-exported for tests).

use axum::{body::Body, extract::Request, middleware::Next, response::Response};
use http_body::{Body as HttpBody, Frame, SizeHint};
use std::{
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
};
use tokio::sync::watch;

/// Extension key for the per-request cancel watch. The chat handler reads the
/// receiver out of extensions and passes it to the pipeline.
#[derive(Clone, Copy, Debug)]
pub struct CancelWatchKey;

impl CancelWatchKey {
    /// Stable name for the handler's manual extension lookup. A method rather
    /// than a `const` so the type stays usable as an extension key.
    pub const NAME: &'static str = "openproxy.cancel_watch";
}

/// Build the (sender, receiver) pair the middleware uses, exposed so tests and
/// the chat handler can mint a pre-constructed pair.
pub fn new_cancel_pair() -> (
    watch::Sender<Option<openproxy_types::CancelReason>>,
    watch::Receiver<Option<openproxy_types::CancelReason>>,
) {
    watch::channel(None)
}

/// Axum middleware: see module docs. Mints a fresh `watch::channel(false)`, puts
/// the receiver in the request extensions under [`CancelWatchKey`], runs the
/// handler, then wraps the *response* body in a [`DisconnectBody`] keyed at the
/// same sender so a hyper write-error into a closed socket also fires the watch.
/// Both wrappers share an `Arc<AtomicBool>` "already fired" latch, so a
/// disconnect surfacing from both sides flips the watch only once.
pub async fn client_disconnect_middleware(mut req: Request, next: Next) -> Response {
    let (tx, rx) = new_cancel_pair();
    let fired = Arc::new(AtomicBool::new(false));

    // The handler clones `tx` for any extra cancel source (deadline watchdog)
    // and threads `rx` into the pipeline.
    req.extensions_mut().insert(CancelWatch {
        tx: tokio::sync::watch::Sender::clone(&tx),
        rx,
    });

    let mut pre_response_guard = PreResponseDisconnectGuard {
        tx: tokio::sync::watch::Sender::clone(&tx),
        fired: Arc::clone(&fired),
        armed: true,
    };

    let mut response = next.run(req).await;

    // Hand off disconnect tracking to `DisconnectBody` now that response headers
    // are ready to be sent.
    pre_response_guard.armed = false;

    // Wrapped regardless of HTTP status: a 4xx on a closed socket is still a
    // disconnect.
    let resp_body = std::mem::replace(response.body_mut(), Body::empty());
    let wrapped = DisconnectBody::new(resp_body, tx, Arc::clone(&fired));
    *response.body_mut() = Body::new(wrapped);

    response
}

/// Fires [`CancelReason::ClientDisconnected`] if the handler future is dropped
/// before returning a [`Response`] (e.g. client disconnects while awaiting the
/// first streaming token or during a unary upstream call).
struct PreResponseDisconnectGuard {
    tx: watch::Sender<Option<openproxy_types::CancelReason>>,
    fired: Arc<AtomicBool>,
    armed: bool,
}

impl Drop for PreResponseDisconnectGuard {
    fn drop(&mut self) {
        if self.armed
            && self
                .fired
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
        {
            let _ = self
                .tx
                .send(Some(openproxy_types::CancelReason::ClientDisconnected));
        }
    }
}

// http_body::Body is implemented directly because it is the only trait that
// surfaces hyper write-errors, which is how a closed socket gets observed.

/// `http_body::Body` wrapper that fires a watch sender on any `poll_frame`
/// error and on a drop before the body reached its natural end.
///
/// Idempotent: the first signal flips the watch, later ones are no-ops.
/// `Poll::Ready(None)` does NOT fire — per the `http_body` contract that means
/// the body is *done*, which for a response is the natural end of the stream.
/// A disconnect surfaces as the explicit `Err` arm or as an early drop.
#[derive(Debug)]
pub struct DisconnectBody<B: HttpBody> {
    inner: B,
    tx: watch::Sender<Option<openproxy_types::CancelReason>>,
    fired: Arc<AtomicBool>,
    complete: bool,
}

impl<B: HttpBody> DisconnectBody<B> {
    /// Wrap `inner`; `tx` is fired idempotently the first time `poll_frame` errors.
    pub fn new(
        inner: B,
        tx: watch::Sender<Option<openproxy_types::CancelReason>>,
        fired: Arc<AtomicBool>,
    ) -> Self {
        let complete = inner.is_end_stream();
        Self {
            inner,
            tx,
            fired,
            complete,
        }
    }
}

impl<B: HttpBody> Drop for DisconnectBody<B> {
    fn drop(&mut self) {
        if !self.complete
            && !self.inner.is_end_stream()
            && self
                .fired
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
        {
            let _ = self
                .tx
                .send(Some(openproxy_types::CancelReason::ClientDisconnected));
        }
    }
}

impl<B: HttpBody + Unpin> HttpBody for DisconnectBody<B> {
    type Data = B::Data;
    type Error = B::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        let result = Pin::new(&mut self.inner).poll_frame(cx);
        if let Poll::Ready(None) = &result {
            self.complete = true;
        } else if let Poll::Ready(Some(Err(_))) = &result {
            // First-error wins. `send` is a no-op if the receiver was dropped
            // (pipeline already finished), so the result is irrelevant; the
            // shared `fired` latch stops the response-body wrapper from
            // double-firing.
            if self
                .fired
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_ok()
            {
                let _ = self
                    .tx
                    .send(Some(openproxy_types::CancelReason::ClientDisconnected));
            }
        }
        result
    }

    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.inner.size_hint()
    }
}

/// Extension newtype carrying the cancel watch: a typed extension rather than a
/// header lookup, so the wire-up is typo-proof and the key stays unambiguous if
/// other `watch` values ever land in extensions. The handler clones `tx` for any
/// extra signal (e.g. a deadline watchdog) and passes `rx` to the pipeline; the
/// middleware's [`DisconnectBody`] wrappers hold their own `tx` clones, so all
/// cancellation sources share one watch.
#[derive(Clone, Debug)]
pub struct CancelWatch {
    pub tx: watch::Sender<Option<openproxy_types::CancelReason>>,
    pub rx: watch::Receiver<Option<openproxy_types::CancelReason>>,
}

impl CancelWatch {
    pub fn new() -> Self {
        let (tx, rx) = new_cancel_pair();
        Self { tx, rx }
    }
}

impl Default for CancelWatch {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[path = "../tests/unit/disconnect.rs"]
mod tests;
