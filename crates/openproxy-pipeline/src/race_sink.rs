use openproxy_adapters::upstream::CancellationToken;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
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

/// All clones share the delivery state, including sinks passed into race lanes.
/// Enqueuing bytes is the commit point: a receiver may consume them immediately.
#[derive(Debug, Clone)]
pub struct DirectSink {
    tx: mpsc::Sender<bytes::Bytes>,
    output: Arc<AtomicU8>,
    /// Set by the prepaid dispatcher before the first chunk. The guard commits
    /// the durable quote and delivery flag once, for the lane that actually
    /// reaches the client.
    delivery: Arc<parking_lot::Mutex<Option<Arc<crate::credit_budget::CreditStreamGuard>>>>,
}

const PENDING: u8 = 0;
const COMMITTED: u8 = 1;
const EXPIRED: u8 = 2;

impl From<mpsc::Sender<bytes::Bytes>> for DirectSink {
    fn from(tx: mpsc::Sender<bytes::Bytes>) -> Self {
        Self {
            tx,
            output: Arc::new(AtomicU8::new(PENDING)),
            delivery: Arc::new(parking_lot::Mutex::new(None)),
        }
    }
}

impl DirectSink {
    pub(crate) fn expire_before_output(&self) -> bool {
        self.output
            .compare_exchange(PENDING, EXPIRED, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    fn has_output(&self) -> bool {
        self.output.load(Ordering::Acquire) == COMMITTED
    }

    fn attach_delivery_guard(&self, guard: Arc<crate::credit_budget::CreditStreamGuard>) {
        // One request per direct sink: replacing a guard is how a retry that
        // never delivered swaps in the quote of the target it is about to try.
        *self.delivery.lock() = Some(guard);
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
            && self
                .output
                .compare_exchange(PENDING, COMMITTED, Ordering::AcqRel, Ordering::Acquire)
                == Err(EXPIRED)
        {
            return Err(StreamSinkError::RotationDeadline);
        }
        permit.send(chunk);
        Ok(())
    }

    async fn send(&self, chunk: bytes::Bytes) -> Result<(), StreamSinkError> {
        // Fail closed: a frame is only counted once it was actually enqueued
        // for the client. Clone the guard out first: a `parking_lot` guard
        // held across an `await` makes this future !Send.
        let delivery = { self.delivery.lock().clone() };
        self.enqueue(chunk.clone()).await?;
        checkpoint_delivered_frame(delivery, &chunk, "prepaid stream").await
    }

    async fn flush_delivery(&self) -> Result<(), StreamSinkError> {
        flush_delivery_guard(&self.delivery, "prepaid stream").await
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
mod tests {
    use super::*;
    use tokio::sync::mpsc;

    #[tokio::test]
    async fn rotation_budget_linearizes_with_the_first_delivered_frame() {
        let (tx, mut rx) = mpsc::channel(4);
        let direct = DirectSink::from(tx);
        let (race, _) = RaceSink::new(direct.clone(), 1);
        assert!(direct.expire_before_output());
        assert_eq!(
            race.handle(0)
                .send(bytes::Bytes::from_static(b"late"))
                .await,
            Err(StreamSinkError::RotationDeadline)
        );
        assert!(matches!(
            rx.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        assert!(!direct.has_output());
        StreamSink::Direct(direct.clone())
            .send_terminal_error(bytes::Bytes::from_static(b"timeout"))
            .await
            .unwrap();
        assert_eq!(rx.recv().await.unwrap(), "timeout");
        assert!(!direct.has_output());

        let (tx, mut rx) = mpsc::channel(4);
        let direct = DirectSink::from(tx);
        let (race, _) = RaceSink::new(direct.clone(), 1);
        let lane = race.handle(0);
        lane.send(bytes::Bytes::from_static(b"first"))
            .await
            .unwrap();
        assert!(!direct.expire_before_output());
        lane.send(bytes::Bytes::from_static(b"next")).await.unwrap();
        assert_eq!(rx.recv().await.unwrap(), "first");
        assert_eq!(rx.recv().await.unwrap(), "next");
    }

    #[tokio::test]
    async fn first_sender_wins() {
        let (tx, mut rx) = mpsc::channel(16);
        let (sink, tokens) = RaceSink::new(tx, 2);
        let h0 = sink.handle(0);
        let h1 = sink.handle(1);

        h0.send(bytes::Bytes::from("chunk0")).await.unwrap();

        assert!(h1.send(bytes::Bytes::from("chunk1")).await.is_err());

        assert!(!tokens[0].is_cancelled());
        assert!(tokens[1].is_cancelled());

        let chunk = rx.recv().await.unwrap();
        assert_eq!(chunk.as_ref(), b"chunk0");
    }

    #[tokio::test]
    async fn winner_can_send_multiple_chunks() {
        let (tx, mut rx) = mpsc::channel(16);
        let (sink, tokens) = RaceSink::new(tx, 2);
        let h0 = sink.handle(0);
        let h1 = sink.handle(1);

        h0.send(bytes::Bytes::from("a")).await.unwrap();
        h0.send(bytes::Bytes::from("b")).await.unwrap();
        h0.send(bytes::Bytes::from("c")).await.unwrap();

        assert!(h1.send(bytes::Bytes::from("x")).await.is_err());

        assert_eq!(rx.recv().await.unwrap().as_ref(), b"a");
        assert_eq!(rx.recv().await.unwrap().as_ref(), b"b");
        assert_eq!(rx.recv().await.unwrap().as_ref(), b"c");
        assert!(!tokens[0].is_cancelled());
        assert!(tokens[1].is_cancelled());
    }

    #[tokio::test]
    async fn concurrent_first_send_only_one_wins() {
        let (tx, mut rx) = mpsc::channel(16);
        let (sink, tokens) = RaceSink::new(tx, 3);
        let h0 = sink.handle(0);
        let h1 = sink.handle(1);
        let h2 = sink.handle(2);

        let (r0, r1, r2) = tokio::join!(
            h0.send(bytes::Bytes::from("0")),
            h1.send(bytes::Bytes::from("1")),
            h2.send(bytes::Bytes::from("2")),
        );

        let wins = [r0.is_ok(), r1.is_ok(), r2.is_ok()];
        assert_eq!(wins.iter().filter(|&&b| b).count(), 1, "exactly one winner");

        let cancelled = [
            tokens[0].is_cancelled(),
            tokens[1].is_cancelled(),
            tokens[2].is_cancelled(),
        ];
        assert_eq!(cancelled.iter().filter(|&&b| b).count(), 2);

        let chunk = rx.recv().await.unwrap();
        assert!(!chunk.is_empty());
    }

    #[tokio::test]
    async fn result_winner_cannot_replace_the_lane_that_sent_bytes() {
        let (tx, mut rx) = mpsc::channel(1);
        let direct = StreamSink::direct(tx);
        let StreamSink::Direct(inner) = &direct else {
            unreachable!()
        };
        let (sink, _) = RaceSink::new(inner.clone(), 2);
        let output_lane = StreamSink::Race(sink.handle(0));
        let result_lane = StreamSink::Race(sink.handle(1));
        output_lane
            .send(bytes::Bytes::from_static(b"partial"))
            .await
            .unwrap();
        assert!(direct.has_output());
        assert!(output_lane.has_output());
        assert!(!result_lane.has_output());
        assert!(
            !result_lane.claim_result(),
            "a success from another lane cannot mask the partial error"
        );
        assert!(output_lane.claim_result());
        assert_eq!(rx.recv().await.unwrap(), "partial");
    }

    #[tokio::test]
    async fn result_before_first_chunk_owns_the_same_arbiter() {
        let (tx, _rx) = mpsc::channel(1);
        let (sink, tokens) = RaceSink::new(tx, 2);
        let result_lane = StreamSink::Race(sink.handle(0));
        let output_lane = StreamSink::Race(sink.handle(1));
        assert!(result_lane.claim_result());
        assert!(tokens[1].is_cancelled());
        assert_eq!(
            output_lane.send(bytes::Bytes::from_static(b"late")).await,
            Err(StreamSinkError::Lost)
        );
    }

    #[tokio::test]
    async fn closed_sink_returns_closed_error() {
        let (tx, _rx) = mpsc::channel::<bytes::Bytes>(1);
        let (sink, _tokens) = RaceSink::new(tx, 1);
        drop(_rx);
        let h0 = sink.handle(0);

        let result = h0.send(bytes::Bytes::from("x")).await;
        assert!(matches!(result, Err(StreamSinkError::Closed)));
    }

    #[tokio::test]
    async fn discard_race_sink_allows_winner_without_closed_channel() {
        let (sink, tokens) = RaceSink::new_discard(2);
        let h0 = StreamSink::Race(sink.handle(0));
        let h1 = StreamSink::Race(sink.handle(1));

        assert_eq!(h0.send(bytes::Bytes::from_static(b"chunk")).await, Ok(()));
        assert!(!tokens[0].is_cancelled());
        assert!(tokens[1].is_cancelled());
        assert_eq!(
            h1.send(bytes::Bytes::from_static(b"late")).await,
            Err(StreamSinkError::Lost)
        );
        assert!(!h0.has_output());
        assert!(h0.claim_result());
        assert!(!h1.claim_result());
    }

    #[cfg(feature = "payments")]
    async fn make_failing_credit_guard() -> Arc<crate::credit_budget::CreditStreamGuard> {
        let (_pool, conn_arc, _path) = crate::test_utils::fresh_pool();
        let key_id = {
            let conn = conn_arc.lock();
            let kid = crate::test_utils::seed_test_api_key(&conn);
            conn.execute(
                "INSERT INTO credit_transactions (api_key_id, kind, amount_units, remaining_units) \
                 VALUES (?1, 'grant', 1000000, 1000000)",
                rusqlite::params![kid.0],
            )
            .expect("seed credit grant");
            kid
        };
        let (mut req, _rx) = crate::test_utils::make_request(openproxy_types::ids::ComboId(1));
        req.api_key_id = Some(key_id);
        let combo = openproxy_types::combos::Combo {
            id: openproxy_types::ids::ComboId(1),
            name: "prepaid-test".into(),
            ..Default::default()
        };
        let target = openproxy_types::combos::ComboTarget {
            id: openproxy_types::ids::ComboTargetId(1),
            combo_id: openproxy_types::ids::ComboId(1),
            provider_id: openproxy_types::ids::ProviderId::new("openai"),
            ..Default::default()
        };
        let model = openproxy_types::models::Model {
            row_id: openproxy_types::ids::ModelRowId(1),
            provider_id: openproxy_types::ids::ProviderId::new("openai"),
            model_id: openproxy_types::ids::ModelId::new("gpt-4o"),
            max_output_tokens: Some(4096),
            ..Default::default()
        };
        // No open reservation intent exists in SQLite for req.request_id, so
        // every checkpoint attempt fails with "intent is no longer open".
        crate::credit_budget::stream_guard(conn_arc, &req, &combo, &target, &model, 128)
            .await
            .expect("stream_guard query succeeds")
            .expect("credit-based key must produce CreditStreamGuard")
    }

    #[cfg(feature = "payments")]
    #[tokio::test(flavor = "multi_thread")]
    async fn checkpoint_delivered_frame_and_flush_fail_closed_when_checkpoint_errors() {
        let sse_delta = bytes::Bytes::from_static(
            b"data: {\"choices\":[{\"delta\":{\"content\":\"billable text\"}}]}\n\n",
        );

        // 1. DirectSink: first frame fails closed with DeliveryNotRecorded (reserved_units == 0).
        let (tx, _rx) = mpsc::channel(4);
        let direct = StreamSink::direct(tx);
        let guard_direct = make_failing_credit_guard().await;
        direct.attach_delivery_guard(Arc::clone(&guard_direct));
        assert_eq!(
            direct.send(sse_delta.clone()).await,
            Err(StreamSinkError::DeliveryNotRecorded)
        );
        assert_eq!(
            direct.flush_delivery().await,
            Err(StreamSinkError::DeliveryNotRecorded)
        );

        // 2. RaceSinkHandle: winning lane also fails closed with DeliveryNotRecorded.
        let (tx_race, _rx_race) = mpsc::channel(4);
        let (race_sink, _tokens) = RaceSink::new(tx_race, 2);
        let lane0 = StreamSink::Race(race_sink.handle(0));
        let guard_race = make_failing_credit_guard().await;
        lane0.attach_delivery_guard(guard_race);
        assert_eq!(
            lane0.send(sse_delta).await,
            Err(StreamSinkError::DeliveryNotRecorded)
        );
        assert_eq!(
            lane0.flush_delivery().await,
            Err(StreamSinkError::DeliveryNotRecorded)
        );
    }
}
