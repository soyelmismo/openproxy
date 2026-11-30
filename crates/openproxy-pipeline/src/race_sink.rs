use openproxy_adapters::upstream::CancellationToken;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use tokio::sync::mpsc;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum StreamSinkError {
    #[error("stream sink closed")]
    Closed,
    #[error("combo rotation deadline exceeded")]
    RotationDeadline,
    #[error("race lost")]
    Lost,
    /// The prepaid-credit delivery evidence could not be committed, so the
    /// chunk was withheld instead of being sent unbilled.
    #[error("stream delivery could not be recorded")]
    DeliveryNotRecorded,
}

#[derive(Debug)]
struct DirectSinkInner {
    output: AtomicU8,
    /// Client-facing SSE protocol format (`0 = Openai`, `1 = Anthropic`, `2 = Responses`),
    /// shared across all clones and race lanes so pre-token gating matches the HTTP bridge.
    client_format: AtomicU8,
    /// Lock-free fast-path gate: `false` when no prepaid delivery guard is attached.
    has_delivery: AtomicBool,
    /// Set by the prepaid dispatcher before the first chunk. The guard commits
    /// the durable quote and delivery flag once, for the lane that actually
    /// reaches the client.
    delivery: parking_lot::Mutex<Option<Arc<crate::credit_budget::CreditStreamGuard>>>,
}

/// All clones share the delivery state, including sinks passed into race lanes.
/// Enqueuing bytes is the commit point: a receiver may consume them immediately.
#[derive(Debug, Clone)]
pub struct DirectSink {
    tx: mpsc::Sender<bytes::Bytes>,
    inner: Arc<DirectSinkInner>,
}

const PENDING: u8 = 0;
const COMMITTED: u8 = 1;
const EXPIRED: u8 = 2;

const CLIENT_FMT_OPENAI: u8 = 0;
const CLIENT_FMT_ANTHROPIC: u8 = 1;
const CLIENT_FMT_RESPONSES: u8 = 2;

fn encode_client_format(fmt: openproxy_types::TargetFormat) -> u8 {
    match fmt {
        openproxy_types::TargetFormat::Anthropic => CLIENT_FMT_ANTHROPIC,
        openproxy_types::TargetFormat::Responses => CLIENT_FMT_RESPONSES,
        _ => CLIENT_FMT_OPENAI,
    }
}

fn decode_client_format(raw: u8) -> openproxy_types::TargetFormat {
    match raw {
        CLIENT_FMT_ANTHROPIC => openproxy_types::TargetFormat::Anthropic,
        CLIENT_FMT_RESPONSES => openproxy_types::TargetFormat::Responses,
        _ => openproxy_types::TargetFormat::Openai,
    }
}

impl From<mpsc::Sender<bytes::Bytes>> for DirectSink {
    fn from(tx: mpsc::Sender<bytes::Bytes>) -> Self {
        Self {
            tx,
            inner: Arc::new(DirectSinkInner {
                output: AtomicU8::new(PENDING),
                client_format: AtomicU8::new(CLIENT_FMT_OPENAI),
                has_delivery: AtomicBool::new(false),
                delivery: parking_lot::Mutex::new(None),
            }),
        }
    }
}

impl DirectSink {
    pub(crate) fn expire_before_output(&self) -> bool {
        self.inner
            .output
            .compare_exchange(PENDING, EXPIRED, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    fn has_output(&self) -> bool {
        self.inner.output.load(Ordering::Acquire) == COMMITTED
    }

    fn attach_delivery_guard(&self, guard: Arc<crate::credit_budget::CreditStreamGuard>) {
        // One request per direct sink: replacing a guard is how a retry that
        // never delivered swaps in the quote of the target it is about to try.
        *self.inner.delivery.lock() = Some(guard);
        self.inner.has_delivery.store(true, Ordering::Release);
    }

    /// Enqueue without touching delivery evidence. Race lanes enqueue through
    /// here only after the winner committed its own guard.
    async fn enqueue(&self, chunk: bytes::Bytes) -> Result<(), StreamSinkError> {
        let permit = self
            .tx
            .reserve()
            .await
            .map_err(|_| StreamSinkError::Closed)?;
        if !chunk.is_empty()
            && self.inner.output.compare_exchange(
                PENDING,
                COMMITTED,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) == Err(EXPIRED)
        {
            return Err(StreamSinkError::RotationDeadline);
        }
        permit.send(chunk);
        Ok(())
    }

    async fn send(&self, chunk: bytes::Bytes) -> Result<(), StreamSinkError> {
        if !self.inner.has_delivery.load(Ordering::Acquire) {
            return self.enqueue(chunk).await;
        }
        // Fail closed: a frame is only counted once it was actually enqueued
        // for the client. Clone the guard out first: a `parking_lot` guard
        // held across an `await` makes this future !Send.
        let delivery = { self.inner.delivery.lock().clone() };
        self.enqueue(chunk.clone()).await?;
        checkpoint_delivered_frame(delivery, &chunk, "prepaid stream").await
    }

    async fn flush_delivery(&self) -> Result<(), StreamSinkError> {
        if !self.inner.has_delivery.load(Ordering::Acquire) {
            return Ok(());
        }
        flush_delivery_guard(&self.inner.delivery, "prepaid stream").await
    }
}

#[derive(Debug, Clone)]
pub enum StreamSink {
    Direct(DirectSink),
    Race(RaceSinkHandle),
    Discard,
}

impl StreamSink {
    pub fn direct(tx: mpsc::Sender<bytes::Bytes>) -> Self {
        Self::Direct(tx.into())
    }

    /// Attach the prepaid delivery guard to this lane. Each race worker owns
    /// its own guard, so a losing lane can never overwrite the quote that the
    /// winning lane committed to the durable intent.
    pub(crate) fn attach_delivery_guard(
        &self,
        guard: Arc<crate::credit_budget::CreditStreamGuard>,
    ) {
        match self {
            StreamSink::Direct(sink) => sink.attach_delivery_guard(guard),
            StreamSink::Race(handle) => handle.attach_delivery_guard(guard),
            StreamSink::Discard => {}
        }
    }

    /// Claim the final result through the same arbiter as the first chunk.
    /// A unary/empty success must not replace another lane's committed stream.
    pub(crate) fn claim_result(&self) -> bool {
        match self {
            Self::Race(handle) => handle.sink.claim_winner(handle.worker_id).is_ok(),
            Self::Direct(_) | Self::Discard => true,
        }
    }

    /// Whether this lane has committed bytes to the client. On the original
    /// Direct sink this covers all lanes; a Race handle covers only its owner.
    /// Discard sinks do not commit, so synchronous partial attempts can retry.
    pub fn has_output(&self) -> bool {
        match self {
            Self::Direct(sink) => sink.has_output(),
            Self::Race(handle) => {
                handle.sink.winner.load(Ordering::Acquire) == handle.worker_id + 1
                    && handle
                        .sink
                        .inner
                        .as_ref()
                        .is_some_and(DirectSink::has_output)
            }
            Self::Discard => false,
        }
    }

    /// Sets the client-facing SSE format on the underlying sink so per-attempt
    /// pre-token buffering matches the HTTP streaming bridge.
    pub fn set_client_format(&self, format: openproxy_types::TargetFormat) {
        let encoded = encode_client_format(format);
        match self {
            Self::Direct(sink) => sink.inner.client_format.store(encoded, Ordering::Release),
            Self::Race(handle) => {
                if let Some(inner) = handle.sink.inner.as_ref() {
                    inner.inner.client_format.store(encoded, Ordering::Release);
                }
            }
            Self::Discard => {}
        }
    }

    /// Returns the client-facing SSE format for meaningful-token gating.
    pub fn client_format(&self) -> openproxy_types::TargetFormat {
        match self {
            Self::Direct(sink) => {
                decode_client_format(sink.inner.client_format.load(Ordering::Acquire))
            }
            Self::Race(handle) => handle
                .sink
                .inner
                .as_ref()
                .map_or(openproxy_types::TargetFormat::Openai, |s| {
                    decode_client_format(s.inner.client_format.load(Ordering::Acquire))
                }),
            Self::Discard => openproxy_types::TargetFormat::Openai,
        }
    }

    pub async fn send(&self, chunk: bytes::Bytes) -> Result<(), StreamSinkError> {
        match self {
            StreamSink::Direct(sink) => sink.send(chunk).await,
            StreamSink::Race(handle) => handle.send(chunk).await,
            StreamSink::Discard => Ok(()),
        }
    }

    /// Send a terminal error from the response bridge after the pipeline has
    /// returned. It shares the data FIFO but is not billable model output and
    /// must still be delivered when the rotation deadline blocked data frames.
    pub async fn send_terminal_error(&self, frame: bytes::Bytes) -> Result<(), StreamSinkError> {
        match self {
            Self::Direct(sink) => sink
                .tx
                .send(frame)
                .await
                .map_err(|_| StreamSinkError::Closed),
            Self::Race(_) => Err(StreamSinkError::Lost),
            Self::Discard => Ok(()),
        }
    }

    /// Persist the last delivered bytes once the stream body is finished.
    pub(crate) async fn flush_delivery(&self) -> Result<(), StreamSinkError> {
        match self {
            StreamSink::Direct(sink) => sink.flush_delivery().await,
            StreamSink::Race(handle) => handle.flush_delivery().await,
            StreamSink::Discard => Ok(()),
        }
    }
}

pub struct RaceSink {
    inner: Option<DirectSink>,
    winner: AtomicUsize,
    worker_tokens: Vec<CancellationToken>,
}

impl std::fmt::Debug for RaceSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RaceSink")
            .field("winner", &self.winner.load(Ordering::Relaxed))
            .field("workers", &self.worker_tokens.len())
            .finish()
    }
}

impl RaceSink {
    pub fn new(
        inner: impl Into<DirectSink>,
        num_workers: usize,
    ) -> (Arc<Self>, Vec<CancellationToken>) {
        let worker_tokens: Vec<CancellationToken> =
            (0..num_workers).map(|_| CancellationToken::new()).collect();
        let sink = Arc::new(Self {
            inner: Some(inner.into()),
            winner: AtomicUsize::new(0),
            worker_tokens: worker_tokens.clone(),
        });
        (sink, worker_tokens)
    }

    /// Creates a race sink in native discard mode (no underlying MPSC channel).
    /// The first lane to send or claim wins and cancels all other workers;
    /// losing lanes receive `StreamSinkError::Lost` while the winner succeeds
    /// without writing to a closed dummy channel.
    pub fn new_discard(num_workers: usize) -> (Arc<Self>, Vec<CancellationToken>) {
        let worker_tokens: Vec<CancellationToken> =
            (0..num_workers).map(|_| CancellationToken::new()).collect();
        let sink = Arc::new(Self {
            inner: None,
            winner: AtomicUsize::new(0),
            worker_tokens: worker_tokens.clone(),
        });
        (sink, worker_tokens)
    }

    pub fn handle(self: &Arc<Self>, worker_id: usize) -> RaceSinkHandle {
        RaceSinkHandle {
            sink: Arc::clone(self),
            worker_id,
            delivery: Arc::new(parking_lot::Mutex::new(None)),
        }
    }

    fn cancel_other_workers(&self, winner_id: usize) {
        for (idx, token) in self.worker_tokens.iter().enumerate() {
            if idx != winner_id {
                token.cancel();
            }
        }
    }

    fn try_register_winner(&self, target: usize, worker_id: usize) -> Result<(), StreamSinkError> {
        match self
            .winner
            .compare_exchange(0, target, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) => {
                self.cancel_other_workers(worker_id);
                Ok(())
            }
            Err(existing) if existing == target => Ok(()),
            Err(_) => Err(StreamSinkError::Lost),
        }
    }

    fn claim_winner(&self, worker_id: usize) -> Result<(), StreamSinkError> {
        let target = worker_id + 1;
        match self.winner.load(Ordering::Acquire) {
            0 => self.try_register_winner(target, worker_id),
            curr if curr == target => Ok(()),
            _ => Err(StreamSinkError::Lost),
        }
    }

    async fn send(
        &self,
        worker_id: usize,
        chunk: bytes::Bytes,
        delivery: &parking_lot::Mutex<Option<Arc<crate::credit_budget::CreditStreamGuard>>>,
    ) -> Result<(), StreamSinkError> {
        // Claim first: only the lane that actually owns the client stream may
        // commit delivery evidence. Clone the guard out of the lock before
        // awaiting (`parking_lot` guard is not `Send`).
        self.claim_winner(worker_id)?;
        let Some(ref inner) = self.inner else {
            return Ok(());
        };
        let guard = { delivery.lock().clone() };
        inner.enqueue(chunk.clone()).await?;
        checkpoint_delivered_frame(guard, &chunk, "prepaid race stream").await
    }
}

async fn checkpoint_delivered_frame(
    delivery: Option<Arc<crate::credit_budget::CreditStreamGuard>>,
    chunk: &[u8],
    label: &str,
) -> Result<(), StreamSinkError> {
    if !chunk.is_empty()
        && let Some(guard) = delivery
        && let Err(error) = guard.record_delivered_frame(chunk).await
    {
        tracing::error!(
            %error,
            "{label}: delivered bytes could not be checkpointed"
        );
        // Before the first checkpoint nothing durable proves delivery, so
        // the stream stops. After one, the already-checkpointed bytes stay
        // billable and the real usage row remains authoritative.
        if guard.reserved_units() == 0 {
            return Err(StreamSinkError::DeliveryNotRecorded);
        }
    }
    Ok(())
}

async fn flush_delivery_guard(
    delivery: &parking_lot::Mutex<Option<Arc<crate::credit_budget::CreditStreamGuard>>>,
    label: &str,
) -> Result<(), StreamSinkError> {
    let guard = { delivery.lock().clone() };
    if let Some(guard) = guard
        && let Err(error) = guard.flush_delivery().await
    {
        tracing::error!(
            %error,
            "{label}: final delivered-byte checkpoint failed"
        );
        return Err(StreamSinkError::DeliveryNotRecorded);
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct RaceSinkHandle {
    sink: Arc<RaceSink>,
    worker_id: usize,
    delivery: Arc<parking_lot::Mutex<Option<Arc<crate::credit_budget::CreditStreamGuard>>>>,
}

impl RaceSinkHandle {
    fn attach_delivery_guard(&self, guard: Arc<crate::credit_budget::CreditStreamGuard>) {
        *self.delivery.lock() = Some(guard);
    }

    pub async fn send(&self, chunk: bytes::Bytes) -> Result<(), StreamSinkError> {
        self.sink.send(self.worker_id, chunk, &self.delivery).await
    }

    async fn flush_delivery(&self) -> Result<(), StreamSinkError> {
        flush_delivery_guard(&self.delivery, "prepaid race stream").await
    }
}

#[cfg(test)]
#[path = "../tests/unit/race_sink.rs"]
mod tests;
