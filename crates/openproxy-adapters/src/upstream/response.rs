//! The response surface returned by `UpstreamClient::call`.
//!
//! `UpstreamResponse` carries the status, headers, and a streaming body.
//! The body is exposed as an `UpstreamBodyStream` — an async iterator
//! over `Bytes` that polls the underlying `hyper::body::Incoming` while
//! also polling the `CancellationToken` and the per-chunk deadline.

use super::cancel::CancellationToken;
use super::compression::BodyDecoding;
use super::error::{UpstreamError, UpstreamResult};
use super::phases::UpstreamPhase;
use bytes::{Bytes, BytesMut};
use http::{HeaderMap, StatusCode};
use std::time::{Duration, Instant};
use tokio::sync::watch;

/// The response returned by `UpstreamClient::call`.
#[derive(Debug)]
pub struct UpstreamResponse {
    pub status: StatusCode,
    pub headers: HeaderMap,
    /// Streaming body. May be empty (zero frames) for 204/304.
    pub body: UpstreamBodyStream,
}

impl UpstreamResponse {
    /// Collect the entire body into a single `Bytes`, honoring the `cancel`
    /// token at every chunk. Prefer `body` directly for large payloads.
    pub async fn collect(self) -> UpstreamResult<Bytes> {
        self.collect_zdr(false).await
    }

    /// Collect the entire body into a single `Bytes`, zeroizing any partially
    /// accumulated chunks when `zdr` is `true` if the read is cancelled, times
    /// out, or errors mid-stream.
    pub async fn collect_zdr(self, zdr: bool) -> UpstreamResult<Bytes> {
        self.body.collect_all_zdr(zdr).await
    }
}

/// Default body limit for non-streaming upstream responses (32 MiB).
/// Buffers the complete payload in memory for downstream deserialization.
pub const NON_STREAMING_BODY_LIMIT_BYTES: u64 = 32 * 1024 * 1024;

/// Body limit for streaming upstream responses (`u64::MAX` / unlimited).
/// Piped chunk-by-chunk to the client with no unbounded heap growth, and
/// governed by phase deadlines and idle-chunk timeouts.
pub const STREAMING_BODY_LIMIT_BYTES: u64 = u64::MAX;

/// Legacy (TLS, proxies, `OPENPROXY_UPSTREAM_TRANSPORT=legacy`) stays an
/// unboxed Incoming. The direct HTTP/1 path owns its connection in the body.
#[cfg(feature = "upstream-hyper")]
pub(crate) enum TransportBody {
    Legacy(hyper::body::Incoming),
    Cooperative(Box<super::cooperative_h1::CooperativeIncoming>),
}

#[cfg(feature = "upstream-hyper")]
impl http_body::Body for TransportBody {
    type Data = Bytes;
    type Error = hyper::Error;

    fn poll_frame(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<hyper::body::Frame<Bytes>, hyper::Error>>> {
        match self.get_mut() {
            Self::Legacy(body) => std::pin::Pin::new(body).poll_frame(cx),
            Self::Cooperative(body) => std::pin::Pin::new(body.as_mut()).poll_frame(cx),
        }
    }
    fn is_end_stream(&self) -> bool {
        match self {
            Self::Legacy(body) => http_body::Body::is_end_stream(body),
            Self::Cooperative(body) => http_body::Body::is_end_stream(body.as_ref()),
        }
    }
    fn size_hint(&self) -> http_body::SizeHint {
        match self {
            Self::Legacy(body) => http_body::Body::size_hint(body),
            Self::Cooperative(body) => http_body::Body::size_hint(body.as_ref()),
        }
    }
}

// Body stream

/// An async stream of `Bytes` chunks coming back from the upstream.
///
/// Wraps a `hyper::body::Incoming` (when the `upstream-hyper` feature is on)
/// and yields `Result<Bytes, UpstreamError>` so the caller can `?`-propagate
/// errors without juggling two error types. Polls the `CancellationToken`
/// between frames; the token need not outlive the stream, which holds a clone.
///
/// `body_chunk_ms` bounds the gap between two consecutive **content-bearing**
/// chunks, not the time since the request started. `last_chunk_at` tracks the
/// latest chunk the caller marked as real content via
/// [`UpstreamBodyStream::note_content_chunk`], and the next per-chunk deadline
/// is `last_chunk_at + body_chunk_ms`. Until the first content chunk is noted
/// every `next_chunk` wait is bounded by `total_deadline`.
///
/// Stub SSE events (`event: message_start`, an empty `data:` line, a
/// `:` keep-alive comment) arrive as bytes on the wire and would reset
/// `last_chunk_at` on their own, starting the chunk-gap timer before any real
/// token. Only the pipeline, which understands SSE semantics, can tell whether
/// a chunk carried content.
/// Measures inter-chunk gaps of a streaming body. Feeds the learned
/// idle-chunk budget (`openproxy-pipeline::latency_budget::chunk_budget`):
/// gaps that a stream actually survived are the honest sample of what
/// `idle_chunk` needs, and the largest one is what the next budget must
/// cover for the same target.
///
/// Gaps start at the second note: the first note only arms the clock. The
/// final interval before EOF counts too, because the stream completed
/// through it. Timed-out streams never reach the success path, so their
/// telemetry is dropped by the caller — censored values never enter the
/// distribution.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct ChunkGapTracker {
    last_note_at: Option<Instant>,
    max_gap_ms: u64,
    total_gap_ms: u64,
    gaps: u32,
}

impl ChunkGapTracker {
    fn note(&mut self, now: Instant) {
        if let Some(last) = self.last_note_at {
            let gap_ms = now.saturating_duration_since(last).as_millis() as u64;
            self.max_gap_ms = self.max_gap_ms.max(gap_ms);
            self.total_gap_ms += gap_ms;
            self.gaps += 1;
        }
        self.last_note_at = Some(now);
    }

    /// Largest survived gap (ms); `None` before the second note.
    fn max_gap_ms(&self) -> Option<u64> {
        (self.gaps > 0).then_some(self.max_gap_ms)
    }

    /// Mean survived gap (ms), integer division — telemetry only.
    fn avg_gap_ms(&self) -> Option<u64> {
        (self.gaps > 0).then(|| self.total_gap_ms / u64::from(self.gaps))
    }
}

pub struct UpstreamBodyStream {
    #[cfg(feature = "upstream-hyper")]
    inner: Option<http_body_util::BodyStream<http_body_util::Limited<TransportBody>>>,
    cancel: CancellationToken,
    /// Cached watch receiver for async cancel notification.
    /// Polled via `changed()` in the hot loop, no per-chunk allocation.
    cancel_rx: watch::Receiver<bool>,
    /// Inverts `content-encoding` before the caller sees any bytes. The
    /// default is a passthrough, so an uncompressed response behaves exactly
    /// as it did before this field existed.
    decoding: Option<Box<BodyDecoding>>,
    last_chunk_at: Option<Instant>,
    body_chunk_ms: u64,
    ttft_deadline: Instant,
    total_deadline: Instant,
    /// When `false` (non-streaming), the body-chunk gap timeout is NOT
    /// applied and only `total_deadline` bounds the read: such a response
    /// arrives as one chunk, because the LLM generates the full reply
    /// server-side before sending anything.
    is_streaming: bool,
    /// Reusable `Sleep` behind `Pin<Box<_>>` for in-place reset without a
    /// timer-wheel register/deregister cycle per chunk.
    sleep: std::pin::Pin<Box<tokio::time::Sleep>>,
    /// Inter-chunk gap telemetry for the learned idle-chunk budget.
    gap_tracker: ChunkGapTracker,
}

impl UpstreamBodyStream {
    /// Wrap a `hyper::body::Incoming`, capping the total bytes read, and
    /// install the content-decoding implied by the response headers.
    ///
    /// `body_chunk_ms` is the max gap between consecutive chunks, not a
    /// deadline relative to the request start: the first chunk is bounded by
    /// `ttft_deadline`, later ones by the gap.
    #[cfg(feature = "upstream-hyper")]
    pub(crate) fn from_hyper(
        body: TransportBody,
        decoding: BodyDecoding,
        cancel: CancellationToken,
        body_chunk_ms: u64,
        deadlines: (Instant, Instant),
        limit: u64,
        is_streaming: bool,
    ) -> Self {
        let (ttft_deadline, total_deadline) = deadlines;
        let limit_usize = usize::try_from(limit).unwrap_or(usize::MAX);
        let limited = http_body_util::Limited::new(body, limit_usize);
        let cancel_rx = cancel.subscribe();
        let initial_deadline = if is_streaming {
            std::cmp::min(ttft_deadline, total_deadline)
        } else {
            total_deadline
        };
        let decoding = decoding.is_decoding().then(|| Box::new(decoding));
        Self {
            inner: Some(http_body_util::BodyStream::new(limited)),
            cancel_rx,
            cancel,
            decoding,
            last_chunk_at: None,
            body_chunk_ms,
            ttft_deadline,
            total_deadline,
            is_streaming,
            sleep: Box::pin(tokio::time::sleep_until(initial_deadline.into())),
            gap_tracker: ChunkGapTracker::default(),
        }
    }

    /// Collect every chunk into one `Bytes`.
    ///
    /// `Err(Cancel)` on cancel; on chunk-gap or total timeout both report
    /// `Timeout(Body)`, since the caller can disambiguate from the request
    /// start instant against `total_deadline`.
    pub async fn collect_all(self) -> UpstreamResult<Bytes> {
        self.collect_all_zdr(false).await
    }

    /// Collect every chunk into one `Bytes`. When `zdr` is `true`, any chunks
    /// buffered before an error, timeout, or future cancellation are zeroized
    /// on drop.
    pub async fn collect_all_zdr(mut self, zdr: bool) -> UpstreamResult<Bytes> {
        struct ZdrChunkGuard {
            chunks: Vec<Bytes>,
            zdr: bool,
        }

        impl Drop for ZdrChunkGuard {
            fn drop(&mut self) {
                if self.zdr {
                    for chunk in &mut self.chunks {
                        openproxy_types::zdr::zeroize_bytes_if_unique(chunk);
                    }
                }
            }
        }

        struct ZdrBytesMutGuard {
            buf: BytesMut,
            zdr: bool,
        }

        impl Drop for ZdrBytesMutGuard {
            fn drop(&mut self) {
                if self.zdr {
                    openproxy_types::zdr::zeroize_bytes_mut(&mut self.buf);
                }
            }
        }

        let cap = NON_STREAMING_BODY_LIMIT_BYTES;
        let Some(first_chunk) = self.next_chunk().await? else {
            return Ok(Bytes::new());
        };
        let mut total_len = first_chunk.len();
        let mut guard = ZdrChunkGuard {
            chunks: vec![first_chunk],
            zdr,
        };
        if (total_len as u64) > cap {
            return Err(UpstreamError::Http(format!(
                "upstream body exceeded {cap}-byte collect_all limit"
            )));
        }
        let Some(second_chunk) = self.next_chunk().await? else {
            guard.zdr = false;
            return Ok(guard.chunks.pop().unwrap_or_default());
        };
        let second_len = second_chunk.len();
        guard.chunks.push(second_chunk);
        total_len = total_len.checked_add(second_len).ok_or_else(|| {
            UpstreamError::Http(format!(
                "upstream body exceeded {cap}-byte collect_all limit"
            ))
        })?;
        if (total_len as u64) > cap {
            return Err(UpstreamError::Http(format!(
                "upstream body exceeded {cap}-byte collect_all limit"
            )));
        }
        while let Some(chunk) = self.next_chunk().await? {
            let chunk_len = chunk.len();
            guard.chunks.push(chunk);
            total_len = total_len.checked_add(chunk_len).ok_or_else(|| {
                UpstreamError::Http(format!(
                    "upstream body exceeded {cap}-byte collect_all limit"
                ))
            })?;
            if (total_len as u64) > cap {
                return Err(UpstreamError::Http(format!(
                    "upstream body exceeded {cap}-byte collect_all limit"
                )));
            }
        }
        let mut out = ZdrBytesMutGuard {
            buf: BytesMut::with_capacity(total_len),
            zdr,
        };
        for chunk in &guard.chunks {
            out.buf.extend_from_slice(chunk);
        }
        out.zdr = false;
        Ok(out.buf.split().freeze())
    }

    /// Deadline for the next `next_chunk` wait: `total_deadline` alone when
    /// non-streaming, else the chunk gap since the last content chunk clamped
    /// by `total_deadline`, or the TTFT deadline before any content chunk.
    fn compute_min_deadline(
        is_streaming: bool,
        last_chunk_at: Option<Instant>,
        body_chunk_ms: u64,
        ttft_deadline: Instant,
        total_deadline: Instant,
    ) -> Instant {
        if !is_streaming {
            return total_deadline;
        }
        match last_chunk_at {
            Some(last) => {
                let chunk_gap_deadline = last + Duration::from_millis(body_chunk_ms);
                std::cmp::min(chunk_gap_deadline, total_deadline)
            }
            None => std::cmp::min(ttft_deadline, total_deadline),
        }
    }

    fn timeout_error_for_gap(
        last_chunk_at: Option<Instant>,
        total_deadline: Instant,
    ) -> UpstreamError {
        let now = Instant::now();
        if last_chunk_at.is_some() {
            if now + Duration::from_millis(5) >= total_deadline {
                UpstreamError::Timeout(UpstreamPhase::Total)
            } else {
                UpstreamError::Timeout(UpstreamPhase::Body)
            }
        } else if now + Duration::from_millis(5) >= total_deadline {
            UpstreamError::Timeout(UpstreamPhase::Total)
        } else {
            UpstreamError::Timeout(UpstreamPhase::Headers)
        }
    }

    #[cfg(feature = "upstream-hyper")]
    fn map_stream_frame<E: std::fmt::Display>(
        res: Option<Result<hyper::body::Frame<Bytes>, E>>,
    ) -> UpstreamResult<Option<Bytes>> {
        match res {
            Some(Ok(frame)) => Ok(Some(frame.into_data().unwrap_or_default())),
            Some(Err(e)) => Err(UpstreamError::Http(e.to_string())),
            None => Ok(None),
        }
    }

    /// Yield the next chunk: `Ok(Some(chunk))` on data, `Ok(None)` on EOF,
    /// `Err(Cancel)`, `Err(Timeout(Body))` on chunk-gap expiry,
    /// `Err(Timeout(Total))` on total-deadline expiry, `Err(Http)` on stream
    /// error, `Err(Decode)` when the wire format could not be inverted.
    ///
    /// When the response carried a `content-encoding`, every frame is inflated
    /// here — before the caller's parser and before error classification — so
    /// downstream code only ever sees plaintext. Decoding happens between
    /// polls, not instead of them, so the cancel token and the chunk/total
    /// deadlines keep bounding the read exactly as before.
    ///
    /// The caller calls [`note_content_chunk`] after parsing a chunk that
    /// carries real model output. Only real content resets the chunk-gap
    /// timer, so the request stays bounded by `total_deadline` until then.
    ///
    /// [`note_content_chunk`]: Self::note_content_chunk
    pub async fn next_chunk(&mut self) -> UpstreamResult<Option<Bytes>> {
        loop {
            if self.cancel.is_cancelled() {
                return Err(UpstreamError::Cancel);
            }

            let min_deadline = Self::compute_min_deadline(
                self.is_streaming,
                self.last_chunk_at,
                self.body_chunk_ms,
                self.ttft_deadline,
                self.total_deadline,
            );

            #[cfg(feature = "upstream-hyper")]
            {
                if Instant::now() >= min_deadline {
                    return Err(Self::timeout_error_for_gap(
                        self.last_chunk_at,
                        self.total_deadline,
                    ));
                }
                // Drain bounded decoder output before waiting for another wire
                // frame. A live SSE connection may not send more input yet.
                if let Some(decoding) = self.decoding.as_mut() {
                    if let Some(decoded) = decoding.take_frame() {
                        return Ok(Some(decoded));
                    }
                    if decoding.can_drain_without_input() {
                        decoding.push(&[])?;
                        continue;
                    }
                }
                let Some(stream) = self.inner.as_mut() else {
                    return match self.decoding.as_mut() {
                        Some(decoding) => decoding.finish(),
                        None => Ok(None),
                    };
                };

                // Reset the reusable Sleep in place instead of building a fresh
                // `sleep_until`: no heap allocation, no register/deregister cycle.
                self.sleep.as_mut().reset(min_deadline.into());

                let frame: UpstreamResult<Option<Bytes>> = tokio::select! {
                    biased;
                    _ = self.cancel_rx.changed() => Err(UpstreamError::Cancel),
                    () = &mut self.sleep => {
                        Err(Self::timeout_error_for_gap(self.last_chunk_at, self.total_deadline))
                    }
                    res = futures_util::StreamExt::next(stream) => {
                        Self::map_stream_frame(res)
                    }
                };

                // EOF: drain whatever the inflater still holds back before
                // declaring the stream over, and surface that plaintext.
                let Some(raw) = frame? else {
                    self.inner = None;
                    return match self.decoding.as_mut() {
                        Some(decoding) => decoding.finish(),
                        None => Ok(None),
                    };
                };

                // Identity responses already own the transport buffer. Do not
                // copy it into the decoder only to split it straight back out.
                // Compressed bodies still go through every validation below.
                let Some(decoding) = self.decoding.as_mut() else {
                    return Ok(Some(raw));
                };

                // A frame that carried no input cannot produce plaintext
                // either (trailers-only frames); hand it back untouched.
                let carried_input = !raw.is_empty();
                decoding.push(&raw)?;
                if let Some(decoded) = decoding.take_frame() {
                    return Ok(Some(decoded));
                }
                if !carried_input {
                    return Ok(Some(Bytes::new()));
                }
                // The next iteration drains pending decoder output or polls
                // for missing input, while checking cancellation and deadlines.
            }

            #[cfg(not(feature = "upstream-hyper"))]
            {
                let _ = (min_deadline, self.body_chunk_ms, self.is_streaming);
                return Ok(None);
            }
        }
    }

    /// Change only the gap used on the next read. This is not a progress
    /// notification and cannot move TTFT, total, cancellation or the last note.
    pub fn set_body_chunk_ms(&mut self, ms: u64) {
        self.body_chunk_ms = ms;
    }

    pub fn body_chunk_ms(&self) -> u64 {
        self.body_chunk_ms
    }

    /// Mark the most recent chunk as real content (token delta, tool-call
    /// fragment, or other payload the pipeline forwarded), resetting the
    /// chunk-gap timer to `last_chunk_at + body_chunk_ms` clamped by
    /// `total_deadline`.
    ///
    /// Until the first call, `next_chunk` bounds every wait by
    /// `total_deadline`: stub events before the first real content chunk do not
    /// start the idle-chunk timer, so a server that opens the stream and goes
    /// silent dies on `total_deadline`.
    ///
    /// Call it after parsing and emitting a content-bearing SSE event:
    /// `content_block_delta` (text_delta, input_json_delta, thinking_delta)
    /// for Anthropic-shaped upstreams, or `choices[0].delta` with non-empty
    /// `content`, `tool_calls` or `reasoning_content` for OpenAI-shaped ones.
    pub fn note_content_chunk(&mut self) {
        let now = Instant::now();
        self.last_chunk_at = Some(now);
        self.gap_tracker.note(now);
    }

    /// Mark verified generation progress without exposing model output.
    /// Pings, block starts, zero/invalid estimates must not call this.
    /// Switches from TTFT to the idle budget, never extending total or
    /// claiming that client-visible content has arrived.
    pub fn note_progress_chunk(&mut self) {
        let now = Instant::now();
        self.last_chunk_at = Some(now);
        self.gap_tracker.note(now);
    }

    /// Inter-chunk gap telemetry snapshot `(max, mean)` in milliseconds for
    /// the usage row. `None` while fewer than two content/progress notes
    /// happened (single-chunk streams carry no measurable gap).
    pub fn chunk_gap_telemetry(&self) -> (Option<u64>, Option<u64>) {
        (self.gap_tracker.max_gap_ms(), self.gap_tracker.avg_gap_ms())
    }
}

impl std::fmt::Debug for UpstreamBodyStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpstreamBodyStream")
            .field("cancelled", &self.cancel.is_cancelled())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
#[path = "../../tests/unit/upstream__response__chunk_gap_tests.rs"]
mod chunk_gap_tests;
