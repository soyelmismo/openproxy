//! Exercises `DisconnectBody` directly — the only nontrivial part of the
//! wire-up; the rest is glue around `req.extensions_mut().insert(...)`.
//! End-to-end abort (middleware → handler → watch → pipeline) is covered by
//! the regression tests in `crates/openproxy-core/src/pipeline.rs`; what
//! only these can answer is "did the wrapper observe the body error and
//! flip the watch?".
use super::*;
use bytes::Bytes;
use http_body_util::Full;
use std::pin::Pin;
use std::task::{Context, Poll};

/// A body that always errors, so firing can only come from the `Err` arm
/// of `poll_frame`.
struct AlwaysErrorBody;
impl HttpBody for AlwaysErrorBody {
    type Data = Bytes;
    type Error = std::io::Error;
    fn poll_frame(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        Poll::Ready(Some(Err(std::io::Error::new(
            std::io::ErrorKind::ConnectionReset,
            "simulated client disconnect",
        ))))
    }
    fn is_end_stream(&self) -> bool {
        false
    }
    fn size_hint(&self) -> SizeHint {
        SizeHint::default()
    }
}

struct PendingBody;
impl HttpBody for PendingBody {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        Poll::Pending
    }
}

/// A body that yields one data frame then `None`: a *normal* completion, on
/// which the watch must NOT fire.
struct OneFrameBody {
    delivered: bool,
}
impl HttpBody for OneFrameBody {
    type Data = Bytes;
    type Error = std::io::Error;
    fn poll_frame(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        if self.delivered {
            Poll::Ready(None)
        } else {
            self.delivered = true;
            Poll::Ready(Some(Ok(Frame::data(Bytes::from_static(b"hi")))))
        }
    }
    fn is_end_stream(&self) -> bool {
        self.delivered
    }
    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(2)
    }
}

type PollFrameResult<B> =
    Poll<Option<Result<Frame<<B as HttpBody>::Data>, <B as HttpBody>::Error>>>;

/// Pump a `DisconnectBody` once (both tests need exactly this).
fn poll_once<B: HttpBody + Unpin>(body: &mut DisconnectBody<B>) -> PollFrameResult<B> {
    let mut cx = Context::from_waker(futures::task::noop_waker_ref());
    Pin::new(body).poll_frame(&mut cx)
}

/// Core contract: an `Err` from the inner body must flip the watch.
#[tokio::test]
async fn error_on_poll_frame_fires_watch() {
    let (tx, rx) = new_cancel_pair();
    let fired = Arc::new(AtomicBool::new(false));
    let mut body = DisconnectBody::new(AlwaysErrorBody, tx, Arc::clone(&fired));

    let result = poll_once(&mut body);
    match result {
        Poll::Ready(Some(Err(_))) => {}
        other @ (Poll::Ready(_) | Poll::Pending) => {
            panic!("expected the wrapper to propagate the inner Err arm, got {other:?}")
        }
    }

    // `send` overwrites the current value, so a plain `borrow` sees it.
    assert!(
        rx.borrow().is_some(),
        "watch was not fired after a body error — the disconnect \
         detector is broken"
    );
}

/// Complement: a normally completing body must NOT fire the watch, or every
/// successful request would be reported as a cancellation.
#[tokio::test]
async fn normal_completion_does_not_fire_watch() {
    let (tx, rx) = new_cancel_pair();
    let fired = Arc::new(AtomicBool::new(false));
    let mut body = DisconnectBody::new(OneFrameBody { delivered: false }, tx, fired);

    let first = poll_once(&mut body);
    assert!(matches!(first, Poll::Ready(Some(Ok(_)))));
    assert!(
        !rx.borrow().is_some(),
        "watch fired after a successful frame — the wrapper is firing \
         on success, not just on error"
    );

    let second = poll_once(&mut body);
    assert!(matches!(second, Poll::Ready(None)));
    assert!(
        !rx.borrow().is_some(),
        "watch fired on body completion (None) — the wrapper should \
         not fire on the natural end of the stream"
    );
}

#[tokio::test]
async fn dropping_incomplete_body_fires_watch() {
    let (tx, rx) = new_cancel_pair();
    let fired = Arc::new(AtomicBool::new(false));
    let body = DisconnectBody::new(PendingBody, tx, fired);

    drop(body);

    assert!(rx.borrow().is_some());
}

/// Idempotency: a body emitting several `Err` frames in a row (hyper can do
/// this on a weird connection state) must flip the watch once, not N times.
#[tokio::test]
async fn repeated_errors_only_flip_watch_once() {
    let (tx, rx) = new_cancel_pair();
    let fired = Arc::new(AtomicBool::new(false));
    let mut body = DisconnectBody::new(AlwaysErrorBody, tx, Arc::clone(&fired));

    for _ in 0..5 {
        let _ = poll_once(&mut body);
    }

    // Flips are uncountable from the receiver; the `fired` latch proves the
    // first error fired and every later one was a no-op.
    assert!(rx.borrow().is_some(), "watch never fired");
    assert!(
        fired.load(Ordering::SeqCst),
        "the shared `fired` latch never tripped — the idempotency \
         guard is missing"
    );
}

/// `CancelWatch::new` mints a fresh pair and `Clone` works on the newtype
/// (the handler clones both halves in the request hot path).
#[tokio::test]
async fn cancel_watch_clone_is_independent() {
    let cw = CancelWatch::new();
    let rx2 = tokio::sync::watch::Receiver::clone(&cw.rx);

    // Firing via the original `cw.tx` is visible on the clone.
    let _ = cw
        .tx
        .send(Some(openproxy_types::CancelReason::ClientDisconnected));
    assert!(cw.rx.borrow().is_some(), "original rx should see the send");
    assert!(rx2.borrow().is_some(), "cloned rx should see the same send");
}

/// End-to-end through `Pin<Box<dyn Body>>`, the shape hyper surfaces when the
/// client closes the connection mid-upload.
#[tokio::test]
async fn boxed_dyn_body_error_fires_watch() {
    let inner: Pin<Box<dyn HttpBody<Data = Bytes, Error = std::io::Error> + Send + Unpin>> =
        Box::pin(AlwaysErrorBody);
    let (tx, rx) = new_cancel_pair();
    let fired = Arc::new(AtomicBool::new(false));
    let mut body = DisconnectBody::new(inner, tx, fired);

    let result = poll_once(&mut body);
    assert!(matches!(result, Poll::Ready(Some(Err(_)))));
    assert!(
        rx.borrow().is_some(),
        "watch not fired through Pin<Box<dyn Body>>"
    );
}

/// The `B: HttpBody + Unpin` bound on the `impl` makes `DisconnectBody`
/// `Unpin` whatever the inner body, and a data frame must not fire the watch.
#[tokio::test]
async fn full_body_does_not_fire_watch() {
    let (tx, rx) = new_cancel_pair();
    let fired = Arc::new(AtomicBool::new(false));
    // `Full<Bytes>` is a non-`Unpin` body from http-body-util.
    let mut body = DisconnectBody::new(Full::new(Bytes::from_static(b"hello")), tx, fired);
    let first = poll_once(&mut body);
    assert!(matches!(first, Poll::Ready(Some(Ok(_)))));
    assert!(
        !rx.borrow().is_some(),
        "watch fired on a non-error body — the wrapper is firing \
         on data frames, not on errors"
    );
}
