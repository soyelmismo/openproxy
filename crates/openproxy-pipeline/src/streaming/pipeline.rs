use std::future::Future;
use std::time::Duration;

use crate::sse::{SseDataOrDone, SseParser, parse_sse_data_or_done};
use crate::streaming::{ChunkEvent, ChunkInterceptor};
use crate::streaming_state::{ChunkResult, StreamContext};
use openproxy_adapters::upstream::{UpstreamBodyStream, UpstreamError, UpstreamPhase};
use openproxy_types::error::CoreError;

const ERROR_DRAIN_TIMEOUT: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, PartialEq, Eq)]
enum DispatchMode {
    Normal,
    ErrorDrain,
}

trait PipelineStep {
    async fn step(
        &mut self,
        ctx: &StreamContext<'_>,
        event: ChunkEvent,
    ) -> Result<ChunkEvent, CoreError>;

    async fn flush_step(
        &mut self,
        ctx: &StreamContext<'_>,
    ) -> Result<Option<ChunkEvent>, CoreError>;
}

struct InterceptorStep<'a, P> {
    processor: &'a mut P,
    stream: &'a mut UpstreamBodyStream,
}

impl<P: ChunkInterceptor> PipelineStep for InterceptorStep<'_, P> {
    async fn step(
        &mut self,
        ctx: &StreamContext<'_>,
        event: ChunkEvent,
    ) -> Result<ChunkEvent, CoreError> {
        self.processor.process_chunk(ctx, self.stream, event).await
    }

    async fn flush_step(
        &mut self,
        ctx: &StreamContext<'_>,
    ) -> Result<Option<ChunkEvent>, CoreError> {
        self.processor.flush(ctx, self.stream).await
    }
}

pub(crate) async fn run_pipeline(
    ctx: &StreamContext<'_>,
    stream: &mut UpstreamBodyStream,
    mut sse_parser: SseParser,
    processor: &mut impl ChunkInterceptor,
) -> Result<ChunkResult, CoreError> {
    // Devin upstreams emit Connect-RPC envelopes (flag + u32BE len + protobuf
    // payload), not newline-framed SSE. Those responses take the binary
    // deframer; every other format keeps the SSE line framer. `saw_eos`
    // tracks the mandatory trailer frame — a stream that closes without it
    // is truncated, not clean (upstream treats it identically).
    let mut devin_deframer = (ctx.target_format == openproxy_types::TargetFormat::Devin)
        .then(openproxy_adapters::adapters::devin::wire::DevinDeframer::new);
    let mut devin_saw_eos = false;

    let is_kiro = ctx.target.provider_id.as_str() == "kiro";
    let mut kiro_deframer = is_kiro.then(openproxy_adapters::adapters::kiro::KiroDeframer::new);

    loop {
        if is_race_cancelled(ctx) {
            return Ok(ChunkResult::Break);
        }

        let bytes = match stream.next_chunk().await {
            Ok(Some(b)) => b,
            Ok(None) => break,
            Err(e) => match map_upstream_stream_error(e, ctx, stream.body_chunk_ms()) {
                Some(err) => {
                    return finalize_error_with_drain(
                        err,
                        drain_complete_sse_and_flush_best_effort(
                            ctx,
                            stream,
                            &mut sse_parser,
                            processor,
                        ),
                    )
                    .await;
                }
                None => break,
            },
        };

        if let Some(deframer) = devin_deframer.as_mut() {
            deframer.push(&bytes);
            loop {
                let frame = match deframer.next_frame() {
                    Ok(frame) => frame,
                    Err(e) => {
                        return finalize_error_with_drain(
                            CoreError::UpstreamConnection(format!("devin frame: {e}")),
                            flush_interceptor_best_effort(ctx, stream, processor),
                        )
                        .await;
                    }
                };
                let Some(frame) = frame else { break };
                devin_saw_eos |= frame.is_end_stream();
                let mut event_bytes = Vec::with_capacity(frame.payload.len() + 1);
                event_bytes.push(frame.flag);
                event_bytes.extend_from_slice(&frame.payload);
                let event = ChunkEvent::Data(bytes::Bytes::from(event_bytes));
                match process_and_dispatch_event(ctx, stream, processor, event).await {
                    Ok(Some(res)) => return Ok(res),
                    Ok(None) => {}
                    Err(err) => {
                        return finalize_error_with_drain(
                            err,
                            flush_interceptor_best_effort(ctx, stream, processor),
                        )
                        .await;
                    }
                }
            }
            continue;
        }

        if let Some(deframer) = kiro_deframer.as_mut() {
            deframer.push(&bytes);
            loop {
                let frame = match deframer.next_frame() {
                    Ok(frame) => frame,
                    Err(e) => {
                        return finalize_error_with_drain(
                            CoreError::UpstreamConnection(format!("kiro frame: {e}")),
                            flush_interceptor_best_effort(ctx, stream, processor),
                        )
                        .await;
                    }
                };
                let Some(frame) = frame else { break };
                let event_type_str = match &frame.event_type {
                    openproxy_adapters::adapters::kiro::KiroEventType::AssistantResponse => {
                        "assistantResponseEvent"
                    }
                    openproxy_adapters::adapters::kiro::KiroEventType::ToolUse => "toolUseEvent",
                    openproxy_adapters::adapters::kiro::KiroEventType::MessageStop => {
                        "messageStopEvent"
                    }
                    openproxy_adapters::adapters::kiro::KiroEventType::ContextUsage => {
                        "contextUsageEvent"
                    }
                    _ => "other",
                };
                let mut event_bytes =
                    Vec::with_capacity(event_type_str.len() + 1 + frame.payload.len());
                event_bytes.extend_from_slice(event_type_str.as_bytes());
                event_bytes.push(0);
                event_bytes.extend_from_slice(&frame.payload);
                let event = ChunkEvent::Data(bytes::Bytes::from(event_bytes));
                match process_and_dispatch_event(ctx, stream, processor, event).await {
                    Ok(Some(res)) => return Ok(res),
                    Ok(None) => {}
                    Err(err) => {
                        return finalize_error_with_drain(
                            err,
                            flush_interceptor_best_effort(ctx, stream, processor),
                        )
                        .await;
                    }
                }
            }
            continue;
        }

        if let Err(err) = sse_parser.push_bytes(bytes) {
            return finalize_error_with_drain(
                err,
                drain_complete_sse_and_flush_best_effort(ctx, stream, &mut sse_parser, processor),
            )
            .await;
        }

        match drain_sse_parser(ctx, stream, &mut sse_parser, processor, false).await {
            Ok(Some(res)) => return Ok(res),
            Ok(None) => {}
            Err(err) => {
                return finalize_error_with_drain(
                    err,
                    flush_interceptor_best_effort(ctx, stream, processor),
                )
                .await;
            }
        }
    }

    if let Some(deframer) = devin_deframer.as_ref() {
        if deframer.has_partial() {
            return finalize_error_with_drain(
                CoreError::UpstreamConnection("devin stream truncated mid-frame".to_string()),
                flush_interceptor_best_effort(ctx, stream, processor),
            )
            .await;
        }
        if !devin_saw_eos {
            return finalize_error_with_drain(
                CoreError::UpstreamConnection(
                    "devin stream terminated before EOS trailer".to_string(),
                ),
                flush_interceptor_best_effort(ctx, stream, processor),
            )
            .await;
        }
    }

    if let Some(res) = match drain_sse_parser(ctx, stream, &mut sse_parser, processor, true).await {
        Ok(res) => res,
        Err(err) => {
            return finalize_error_with_drain(
                err,
                flush_interceptor_best_effort(ctx, stream, processor),
            )
            .await;
        }
    } {
        return Ok(res);
    }

    if let Some(res) = flush_interceptor(ctx, stream, processor).await? {
        return Ok(res);
    }

    Ok(ChunkResult::Break)
}

async fn finalize_error_with_drain<F: Future<Output = ()>>(
    primary_err: CoreError,
    drain_and_flush: F,
) -> Result<ChunkResult, CoreError> {
    let _ = tokio::time::timeout(ERROR_DRAIN_TIMEOUT, drain_and_flush).await;
    Err(primary_err)
}

fn next_sse_frame(sse_parser: &mut SseParser, is_openai: bool) -> Option<bytes::Bytes> {
    if is_openai {
        sse_parser.next_openai_frame()
    } else {
        sse_parser.next_line()
    }
}

fn take_trailing_sse_frame(sse_parser: &mut SseParser) -> Option<bytes::Bytes> {
    if sse_parser.is_empty() {
        None
    } else {
        let bytes = sse_parser.remaining_bytes();
        Some(bytes.to_vec().into())
    }
}

fn is_sse_done_frame(frame: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(frame) else {
        return false;
    };
    text.lines()
        .any(|line| matches!(parse_sse_data_or_done(line.trim_end()), SseDataOrDone::Done))
}

async fn drain_sse_parser(
    ctx: &StreamContext<'_>,
    stream: &mut UpstreamBodyStream,
    sse_parser: &mut SseParser,
    processor: &mut impl ChunkInterceptor,
    include_trailing: bool,
) -> Result<Option<ChunkResult>, CoreError> {
    let mut step = InterceptorStep { processor, stream };
    drain_sse_parser_with_mode(
        ctx,
        sse_parser,
        &mut step,
        include_trailing,
        DispatchMode::Normal,
    )
    .await
}

async fn drain_sse_parser_with_mode(
    ctx: &StreamContext<'_>,
    sse_parser: &mut SseParser,
    step: &mut impl PipelineStep,
    include_trailing: bool,
    mode: DispatchMode,
) -> Result<Option<ChunkResult>, CoreError> {
    let is_openai = ctx.target_format == openproxy_types::TargetFormat::Openai;
    while let Some(line_bytes) = next_sse_frame(sse_parser, is_openai) {
        if mode == DispatchMode::ErrorDrain && is_sse_done_frame(&line_bytes) {
            return Ok(Some(ChunkResult::Break));
        }
        if let Some(res) =
            process_and_dispatch_event_with_mode(ctx, step, ChunkEvent::Data(line_bytes), mode)
                .await?
        {
            return Ok(Some(res));
        }
    }
    if include_trailing
        && let Some(trailing) = take_trailing_sse_frame(sse_parser)
        && let Some(res) =
            process_and_dispatch_event_with_mode(ctx, step, ChunkEvent::Data(trailing), mode)
                .await?
    {
        return Ok(Some(res));
    }
    Ok(None)
}

async fn flush_interceptor(
    ctx: &StreamContext<'_>,
    stream: &mut UpstreamBodyStream,
    processor: &mut impl ChunkInterceptor,
) -> Result<Option<ChunkResult>, CoreError> {
    let mut step = InterceptorStep { processor, stream };
    flush_interceptor_with_mode(ctx, &mut step, DispatchMode::Normal).await
}

async fn flush_interceptor_with_mode(
    ctx: &StreamContext<'_>,
    step: &mut impl PipelineStep,
    mode: DispatchMode,
) -> Result<Option<ChunkResult>, CoreError> {
    if is_aborted(ctx, mode) {
        return Ok(Some(ChunkResult::Break));
    }
    let Some(event) = step.flush_step(ctx).await? else {
        return Ok(None);
    };
    if is_aborted(ctx, mode) {
        return Ok(Some(ChunkResult::Break));
    }
    handle_event_dispatch(event, ctx, mode).await
}

async fn flush_interceptor_best_effort(
    ctx: &StreamContext<'_>,
    stream: &mut UpstreamBodyStream,
    processor: &mut impl ChunkInterceptor,
) {
    let mut step = InterceptorStep { processor, stream };
    flush_interceptor_best_effort_step(ctx, &mut step).await;
}

async fn flush_interceptor_best_effort_step(ctx: &StreamContext<'_>, step: &mut impl PipelineStep) {
    if should_skip_error_drain(ctx) {
        return;
    }
    let _ = flush_interceptor_with_mode(ctx, step, DispatchMode::ErrorDrain).await;
}

async fn drain_complete_sse_and_flush_best_effort(
    ctx: &StreamContext<'_>,
    stream: &mut UpstreamBodyStream,
    sse_parser: &mut SseParser,
    processor: &mut impl ChunkInterceptor,
) {
    let mut step = InterceptorStep { processor, stream };
    drain_complete_sse_and_flush_best_effort_step(ctx, sse_parser, &mut step).await;
}

async fn drain_complete_sse_and_flush_best_effort_step(
    ctx: &StreamContext<'_>,
    sse_parser: &mut SseParser,
    step: &mut impl PipelineStep,
) {
    if should_skip_error_drain(ctx) {
        return;
    }
    if let Ok(None) =
        drain_sse_parser_with_mode(ctx, sse_parser, step, false, DispatchMode::ErrorDrain).await
        && !should_skip_error_drain(ctx)
    {
        let _ = flush_interceptor_with_mode(ctx, step, DispatchMode::ErrorDrain).await;
    }
}

fn is_race_cancelled(ctx: &StreamContext<'_>) -> bool {
    ctx.req
        .race_cancel
        .as_ref()
        .is_some_and(openproxy_adapters::CancellationToken::is_cancelled)
}

fn is_client_disconnected(ctx: &StreamContext<'_>) -> bool {
    ctx.req.client_disconnected.borrow().is_some()
}

fn should_skip_error_drain(ctx: &StreamContext<'_>) -> bool {
    is_race_cancelled(ctx) || is_client_disconnected(ctx)
}

fn is_aborted(ctx: &StreamContext<'_>, mode: DispatchMode) -> bool {
    match mode {
        DispatchMode::Normal => is_race_cancelled(ctx),
        DispatchMode::ErrorDrain => should_skip_error_drain(ctx),
    }
}

fn map_upstream_stream_error(
    e: UpstreamError,
    ctx: &StreamContext<'_>,
    idle_ms: u64,
) -> Option<CoreError> {
    match e {
        UpstreamError::Timeout(UpstreamPhase::Headers) => Some(CoreError::UpstreamTimeout {
            phase: "ttft".into(),
            ms: ctx.resolved_timeouts.ttft.as_millis() as u64,
        }),
        UpstreamError::Timeout(UpstreamPhase::Body) => Some(CoreError::UpstreamTimeout {
            phase: "idle_chunk".into(),
            ms: idle_ms,
        }),
        UpstreamError::Timeout(UpstreamPhase::Total) => Some(CoreError::UpstreamTimeout {
            phase: "total".into(),
            ms: ctx.resolved_timeouts.total.as_millis() as u64,
        }),
        UpstreamError::Cancel => None,
        UpstreamError::Connection(msg)
        | UpstreamError::Tls(msg)
        | UpstreamError::Http(msg)
        | UpstreamError::Decode(msg)
        | UpstreamError::Invalid(msg) => {
            Some(CoreError::UpstreamConnection(format!("stream read: {msg}")))
        }
        UpstreamError::Timeout(_) => {
            Some(CoreError::UpstreamConnection(format!("stream read: {e}")))
        }
        _ => Some(CoreError::UpstreamConnection(format!("stream read: {e:?}"))),
    }
}

async fn handle_event_dispatch(
    event: ChunkEvent,
    ctx: &StreamContext<'_>,
    mode: DispatchMode,
) -> Result<Option<ChunkResult>, CoreError> {
    match event {
        ChunkEvent::Data(bytes) => {
            if mode == DispatchMode::ErrorDrain && is_sse_done_frame(&bytes) {
                return Ok(Some(ChunkResult::Break));
            }
            match ctx.sink.send(bytes).await {
                Ok(()) => Ok(None),
                Err(crate::race_sink::StreamSinkError::Lost) => {
                    Err(CoreError::UpstreamConnection("sink lost".to_string()))
                }
                Err(_) if mode == DispatchMode::ErrorDrain => Ok(Some(ChunkResult::Break)),
                Err(_) => Ok(None),
            }
        }
        ChunkEvent::Skip => Ok(None),
        ChunkEvent::Done => Ok(Some(ChunkResult::Break)),
        ChunkEvent::Return(r) => Ok(Some(ChunkResult::Return(r))),
    }
}

async fn process_and_dispatch_event(
    ctx: &StreamContext<'_>,
    stream: &mut UpstreamBodyStream,
    processor: &mut impl ChunkInterceptor,
    event: ChunkEvent,
) -> Result<Option<ChunkResult>, CoreError> {
    let mut step = InterceptorStep { processor, stream };
    process_and_dispatch_event_with_mode(ctx, &mut step, event, DispatchMode::Normal).await
}

async fn process_and_dispatch_event_with_mode(
    ctx: &StreamContext<'_>,
    step: &mut impl PipelineStep,
    event: ChunkEvent,
    mode: DispatchMode,
) -> Result<Option<ChunkResult>, CoreError> {
    if is_aborted(ctx, mode) {
        return Ok(Some(ChunkResult::Break));
    }
    let processed = step.step(ctx, event).await?;
    if is_aborted(ctx, mode) {
        return Ok(Some(ChunkResult::Break));
    }
    handle_event_dispatch(processed, ctx, mode).await
}

#[cfg(test)]
#[path = "../../tests/unit/streaming__pipeline.rs"]
mod tests;
