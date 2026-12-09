use super::{
    DispatchMode, PipelineStep, drain_complete_sse_and_flush_best_effort_step,
    finalize_error_with_drain, flush_interceptor_best_effort_step, handle_event_dispatch,
    is_sse_done_frame, next_sse_frame, take_trailing_sse_frame,
};
use crate::race_sink::StreamSink;
use crate::sse::SseParser;
use crate::streaming::ChunkEvent;
use crate::streaming_state::{ChunkResult, StreamContext};
use bytes::Bytes;
use openproxy_types::CancelReason;
use openproxy_types::combos::{Combo, ComboTarget, Strategy};
use openproxy_types::config::TimeoutsConfig;
use openproxy_types::error::CoreError;
use openproxy_types::ids::{ComboId, ComboTargetId, ModelId, ModelRowId, ProviderId};
use openproxy_types::models::Model;
use std::time::{Duration, Instant};

struct TestContextHarness {
    combo: Combo,
    target: ComboTarget,
    model: Model,
    req: crate::PipelineRequest,
    dis_tx: tokio::sync::watch::Sender<Option<CancelReason>>,
    timeouts: crate::timeouts::Timeouts,
    started: Instant,
}

impl TestContextHarness {
    fn new(sink: &StreamSink) -> Self {
        let combo_id = ComboId(1);
        let (mut req, dis_tx) = crate::test_utils::make_request(combo_id);
        req.stream_sink = Some(sink.clone());
        let combo = Combo {
            id: combo_id,
            name: "test-combo".to_string(),
            strategy: Strategy::Priority,
            race_size: 1,
            ..Default::default()
        };
        let target = ComboTarget {
            id: ComboTargetId(1),
            combo_id,
            provider_id: ProviderId::new("prov-test"),
            model_row_id: Some(ModelRowId(1)),
            priority_order: 1,
            ..Default::default()
        };
        let model = Model {
            row_id: ModelRowId(1),
            provider_id: ProviderId::new("prov-test"),
            model_id: ModelId::new("m"),
            target_format: openproxy_types::TargetFormat::Openai,
            active: true,
            ..Default::default()
        };
        let timeouts = crate::timeouts::Timeouts::from_config(&TimeoutsConfig::default());
        Self {
            combo,
            target,
            model,
            req,
            dis_tx,
            timeouts,
            started: Instant::now(),
        }
    }

    fn context<'a>(&'a self, sink: &'a StreamSink) -> StreamContext<'a> {
        StreamContext {
            req: &self.req,
            combo: &self.combo,
            target: &self.target,
            model: &self.model,
            target_format: openproxy_types::TargetFormat::Openai,
            sink,
            trace_id: "test-trace",
            chunk_id: "test-chunk",
            model_name: "m",
            started: self.started,
            attempt: 1,
            race_size: 1,
            created: 1000,
            connect_and_send_ms: 5,
            resolved_timeouts: &self.timeouts,
            proxy_url: None,
            proxy_status: None,
        }
    }
}

struct MockStep {
    processed: usize,
    flushed: usize,
    flush_payload: Option<Bytes>,
}

impl MockStep {
    fn new(flush_payload: Option<Bytes>) -> Self {
        Self {
            processed: 0,
            flushed: 0,
            flush_payload,
        }
    }
}

impl PipelineStep for MockStep {
    async fn step(
        &mut self,
        _ctx: &StreamContext<'_>,
        event: ChunkEvent,
    ) -> Result<ChunkEvent, CoreError> {
        self.processed += 1;
        Ok(event)
    }

    async fn flush_step(
        &mut self,
        _ctx: &StreamContext<'_>,
    ) -> Result<Option<ChunkEvent>, CoreError> {
        self.flushed += 1;
        Ok(self.flush_payload.take().map(ChunkEvent::Data))
    }
}

#[tokio::test]
async fn finalize_error_with_drain_flushes_queued_frames_before_returning_error() {
    let mut parser = SseParser::new(4096);
    parser
        .push_bytes(Bytes::from_static(
            b"data: {\"id\":1}\n\ndata: {\"id\":2}\n\ndata: {\"partial\":true",
        ))
        .expect("push_bytes ok");

    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let sink = StreamSink::direct(tx);

    // On an error exit (e.g. upstream read error or truncation), complete queued
    // frames and any buffered interceptor flush are delivered before Err is returned.
    let result = finalize_error_with_drain(
        CoreError::UpstreamConnection("devin stream truncated mid-frame".to_string()),
        async {
            while let Some(frame) = next_sse_frame(&mut parser, true) {
                let _ = sink.send(frame).await;
            }
            let _ = sink
                .send(Bytes::from_static(b"data: {\"flushed\":true}\n\n"))
                .await;
        },
    )
    .await;

    let Err(err) = result else {
        panic!("primary truncation error must be preserved");
    };
    assert!(
        err.to_string().contains("devin stream truncated mid-frame"),
        "unexpected error: {err}"
    );

    let first = rx.try_recv().expect("first queued frame drained");
    let second = rx.try_recv().expect("second queued frame drained");
    let flushed = rx.try_recv().expect("interceptor flush delivered");
    assert_eq!(first.as_ref(), b"data: {\"id\":1}\n\n");
    assert_eq!(second.as_ref(), b"data: {\"id\":2}\n\n");
    assert_eq!(flushed.as_ref(), b"data: {\"flushed\":true}\n\n");
    assert!(
        rx.try_recv().is_err(),
        "partial tail must not drain on error"
    );

    // On clean EOF, the trailing partial frame is still extractable.
    let tail = take_trailing_sse_frame(&mut parser).expect("trailing frame present");
    assert_eq!(tail.as_ref(), b"data: {\"partial\":true");
}

#[tokio::test]
async fn finalize_error_with_drain_bounds_backpressured_sink_with_timeout() {
    let (tx, _rx) = tokio::sync::mpsc::channel(1);
    let sink = StreamSink::direct(tx);
    // Saturate the single channel slot so the next send blocks under backpressure.
    sink.send(Bytes::from_static(b"data: {\"fill\":1}\n\n"))
        .await
        .expect("fill channel");

    let started = Instant::now();
    let result = finalize_error_with_drain(
        CoreError::UpstreamConnection("upstream reset".to_string()),
        async {
            let _ = sink
                .send(Bytes::from_static(b"data: {\"blocked\":true}\n\n"))
                .await;
        },
    )
    .await;
    let elapsed = started.elapsed();

    let Err(err) = result else {
        panic!("primary error must be returned when drain times out");
    };
    assert!(err.to_string().contains("upstream reset"));
    assert!(
        elapsed >= Duration::from_millis(200),
        "expected drain to wait up to the bounded timeout, elapsed={elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(2),
        "drain must not hang indefinitely on backpressure, elapsed={elapsed:?}"
    );
}

#[tokio::test]
async fn error_drain_aborts_immediately_when_client_disconnected() {
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let sink = StreamSink::direct(tx);
    let harness = TestContextHarness::new(&sink);
    harness
        .dis_tx
        .send(Some(CancelReason::ClientDisconnected))
        .expect("mark client disconnected");
    let ctx = harness.context(&sink);

    let mut parser = SseParser::new(4096);
    parser
        .push_bytes(Bytes::from_static(
            b"data: {\"id\":1}\n\ndata: {\"id\":2}\n\n",
        ))
        .expect("push_bytes ok");

    let mut step = MockStep::new(Some(Bytes::from_static(b"data: {\"flushed\":true}\n\n")));
    drain_complete_sse_and_flush_best_effort_step(&ctx, &mut parser, &mut step).await;
    flush_interceptor_best_effort_step(&ctx, &mut step).await;

    assert_eq!(step.processed, 0, "disconnected client must skip SSE drain");
    assert_eq!(step.flushed, 0, "disconnected client must skip flush");
    assert!(rx.try_recv().is_err(), "no frames may be sent");
}

#[tokio::test]
async fn error_drain_stops_immediately_on_closed_sink_and_skips_flush() {
    let (tx, rx) = tokio::sync::mpsc::channel(8);
    drop(rx);
    let sink = StreamSink::direct(tx);
    let harness = TestContextHarness::new(&sink);
    let ctx = harness.context(&sink);

    let dispatch_res = handle_event_dispatch(
        ChunkEvent::Data(Bytes::from_static(b"data: {\"probe\":1}\n\n")),
        &ctx,
        DispatchMode::ErrorDrain,
    )
    .await;
    assert!(
        matches!(dispatch_res, Ok(Some(ChunkResult::Break))),
        "closed sink must break immediately in error-drain mode"
    );

    let mut parser = SseParser::new(4096);
    parser
        .push_bytes(Bytes::from_static(
            b"data: {\"id\":1}\n\ndata: {\"id\":2}\n\ndata: {\"id\":3}\n\n",
        ))
        .expect("push_bytes ok");

    let mut step = MockStep::new(Some(Bytes::from_static(b"data: {\"flushed\":true}\n\n")));
    drain_complete_sse_and_flush_best_effort_step(&ctx, &mut parser, &mut step).await;

    assert_eq!(
        step.processed, 1,
        "drain must stop on first closed-sink error instead of sending remaining frames"
    );
    assert_eq!(
        step.flushed, 0,
        "flush must be skipped when drain breaks on sink error"
    );
}

#[tokio::test]
async fn error_drain_preserves_primary_error_and_omits_done_sentinel_and_flush() {
    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let sink = StreamSink::direct(tx);
    let harness = TestContextHarness::new(&sink);
    let ctx = harness.context(&sink);

    let mut parser = SseParser::new(4096);
    parser
        .push_bytes(Bytes::from_static(
            b"data: {\"id\":1}\n\ndata: [DONE]\n\ndata: {\"id\":2}\n\n",
        ))
        .expect("push_bytes ok");

    let mut step = MockStep::new(Some(Bytes::from_static(b"data: {\"flushed\":true}\n\n")));
    let result = finalize_error_with_drain(
        CoreError::UpstreamConnection("upstream truncated".to_string()),
        drain_complete_sse_and_flush_best_effort_step(&ctx, &mut parser, &mut step),
    )
    .await;

    let Err(err) = result else {
        panic!("primary error must be preserved");
    };
    assert!(err.to_string().contains("upstream truncated"));
    assert_eq!(
        step.processed, 1,
        "[DONE] sentinel must not be processed on error drain"
    );
    assert_eq!(
        step.flushed, 0,
        "flush_interceptor must be skipped when drain returns Ok(Some(_))"
    );

    let first = rx.try_recv().expect("pre-DONE frame must still drain");
    assert_eq!(first.as_ref(), b"data: {\"id\":1}\n\n");
    assert!(
        rx.try_recv().is_err(),
        "[DONE] and subsequent/flush frames must not be emitted on error path"
    );
}

#[tokio::test]
async fn error_drain_suppresses_done_from_flush_and_matches_done_variants() {
    assert!(is_sse_done_frame(b"data: [DONE]\n\n"));
    assert!(is_sse_done_frame(b"data: [DONE]\r\n\r\n"));
    assert!(is_sse_done_frame(b"data:[DONE]"));
    assert!(!is_sse_done_frame(
        b"data: {\"choices\":[{\"delta\":{\"content\":\"[DONE]\"}}]}\n\n"
    ));

    let (tx, mut rx) = tokio::sync::mpsc::channel(8);
    let sink = StreamSink::direct(tx);
    let harness = TestContextHarness::new(&sink);
    let ctx = harness.context(&sink);

    let mut step = MockStep::new(Some(Bytes::from_static(b"data: [DONE]\n\n")));
    flush_interceptor_best_effort_step(&ctx, &mut step).await;

    assert_eq!(step.flushed, 1);
    assert!(
        rx.try_recv().is_err(),
        "[DONE] returned by flush must not be emitted on error path"
    );
}
