mod devin;
mod kiro;
mod normalizer;
mod openai;
mod processor;
mod reasoning_progress;
#[cfg(test)]
#[path = "../tests/unit/streaming_state__tests/mod.rs"]
mod tests;
mod translated;

pub use normalizer::{ReasoningNormalizer, ToolCallAccumulator};
pub(crate) use processor::ChunkProcessor;

use crate::race_sink::StreamSink;
use crate::sse::AnthropicToolUseAccumulator;
use crate::sse::SseParser;
use crate::sse_accumulator::ResponseAccumulator;
use crate::translation::OpenAIUsage;
use crate::{PipelineRequest, PipelineResult};
use openproxy_types::combos::{Combo, ComboTarget};
use openproxy_types::error::CoreError;
use openproxy_types::models::Model;
use std::time::Instant;

pub(crate) struct StreamingState {
    pub sse_parser: SseParser,
    /// Raw upstream usage, exactly as observed (including explicit zeros).
    /// This is what the usage tracker persists.
    pub usage: Option<OpenAIUsage>,
    /// Per-field presence of [`Self::usage`], carried from the parser that
    /// observed each field. Never reconstructed from a reserialized body.
    pub usage_presence: openproxy_types::UsagePresence,
    /// Client-facing view of [`Self::usage`] after the injected-system-prefix
    /// discount. Kept separate so a client-only adjustment never contaminates
    /// the observed/billable record.
    pub client_usage: Option<OpenAIUsage>,
    pub upstream_message_id: Option<String>,
    pub ttft_ms: Option<u64>,
    pub stop_reason: Option<String>,
    pub normalizer: ReasoningNormalizer,
    pub tool_use_acc: std::collections::HashMap<u32, AnthropicToolUseAccumulator>,
    pub tool_call_index_counter: u32,
    pub gemini_thought_signature: Option<String>,
    pub current_event_type: Option<String>,
    pub done_sent: bool,
    pub meaningful_token_sent: bool,
    pub pre_token_buf: std::collections::VecDeque<bytes::Bytes>,
    pub acc: Option<ResponseAccumulator>,
    pub responses_sse_state: crate::sse::ResponsesSseState,
    pub commandcode_sse_state: crate::sse::CommandCodeSseState,
    pub pii_stage: Option<crate::pii::PiiRestorationStage>,
    pub tool_name_restore: Option<std::collections::HashMap<String, String>>,
    /// Contadores metadata-only de razonamiento (hidden thinking). No
    /// alteran streaming: solo observan.
    pub reasoning_progress: reasoning_progress::ReasoningProgress,
    /// Inter-chunk gap telemetry (max/mean, ms) captured when the stream
    /// loop finishes successfully. Recorded on the usage row so the learned
    /// idle-chunk budget (`latency_budget::chunk_budget`) sees only gaps
    /// real streams survived. `None` for failed attempts and unary requests.
    pub max_chunk_gap_ms: Option<u64>,
    pub avg_chunk_gap_ms: Option<u64>,
    /// True una vez emitido el evento `info` de primera actividad de
    /// razonamiento (evita ruido: como máximo uno por request).
    reasoning_first_logged: bool,
    /// Estado del traductor Devin (índices de tool-call por id, último stop
    /// reason para el chunk terminal). Boxed para no inflar la future del
    /// pipeline en formatos que nunca lo tocan.
    /// `target_format == Devin`.
    pub devin: Box<crate::sse::devin::DevinStreamState>,
    pub kiro: Box<crate::sse::kiro::KiroStreamState>,
}

pub(crate) struct StreamContext<'a> {
    pub req: &'a PipelineRequest,
    pub combo: &'a Combo,
    pub target: &'a ComboTarget,
    pub model: &'a Model,
    pub target_format: openproxy_types::TargetFormat,
    pub sink: &'a StreamSink,
    pub trace_id: &'a str,
    pub chunk_id: &'a str,
    pub model_name: &'a str,
    pub started: Instant,
    pub attempt: u8,
    pub race_size: u8,
    pub created: u64,
    pub connect_and_send_ms: u64,
    pub resolved_timeouts: &'a crate::timeouts::Timeouts,
    pub proxy_url: Option<String>,
    pub proxy_status: Option<String>,
}

pub(crate) enum ChunkResult {
    Break,
    Return(Box<PipelineResult>),
}

impl StreamingState {
    pub fn new(needs_accumulator: bool) -> Self {
        Self {
            sse_parser: SseParser::new(crate::sse::MAX_SSE_LINE_BYTES),
            usage: None,
            usage_presence: openproxy_types::UsagePresence::none(),
            client_usage: None,
            upstream_message_id: None,
            ttft_ms: None,
            stop_reason: None,
            normalizer: ReasoningNormalizer::new(),
            tool_use_acc: std::collections::HashMap::new(),
            tool_call_index_counter: 0,
            gemini_thought_signature: None,
            current_event_type: None,
            done_sent: false,
            meaningful_token_sent: false,
            pre_token_buf: std::collections::VecDeque::new(),
            acc: if needs_accumulator {
                Some(ResponseAccumulator::new())
            } else {
                None
            },
            responses_sse_state: crate::sse::ResponsesSseState::default(),
            commandcode_sse_state: crate::sse::CommandCodeSseState::default(),
            pii_stage: None,
            tool_name_restore: None,
            reasoning_progress: reasoning_progress::ReasoningProgress::default(),
            max_chunk_gap_ms: None,
            avg_chunk_gap_ms: None,
            reasoning_first_logged: false,
            devin: Box::new(crate::sse::devin::DevinStreamState::default()),
            kiro: Box::new(crate::sse::kiro::KiroStreamState::default()),
        }
    }

    pub(crate) async fn run_stream_loop(
        &mut self,
        ctx: &StreamContext<'_>,
        dispatcher: &crate::dispatcher::UpstreamDispatcher,
        stream: &mut openproxy_adapters::upstream::UpstreamBodyStream,
    ) -> Result<ChunkResult, CoreError> {
        let sse_parser = std::mem::replace(&mut self.sse_parser, crate::sse::SseParser::new(0));
        let mut processor = ChunkProcessor {
            state: self,
            dispatcher,
        };
        let pipeline_result =
            crate::streaming::pipeline::run_pipeline(ctx, stream, sse_parser, &mut processor)
                .await?;
        // The stream ended without a timeout error (the `?` above propagates
        // failures): every gap it carried was survived, so the telemetry is a
        // valid sample for the learned idle-chunk budget. Failed streams and
        // unary requests never populate these fields. Assign through
        // `processor.state` — `processor` still borrows `self`.
        (
            processor.state.max_chunk_gap_ms,
            processor.state.avg_chunk_gap_ms,
        ) = stream.chunk_gap_telemetry();
        if let ChunkResult::Return(_) = pipeline_result {
            return Ok(pipeline_result);
        }

        if ctx
            .req
            .race_cancel
            .as_ref()
            .is_some_and(openproxy_adapters::CancellationToken::is_cancelled)
            && !processor.state.done_sent
        {
            let fail_ctx = processor.state.make_failure_context(ctx);
            return Ok(ChunkResult::Return(Box::new(
                dispatcher.fail_stream_client_disconnected(fail_ctx).await,
            )));
        }
        Ok(ChunkResult::Break)
    }

    /// Sends an SSE chunk to `sink`, buffering non-token frames per attempt until
    /// the first meaningful token for `sink.client_format()` arrives.
    pub(crate) async fn send_gated(
        &mut self,
        sink: &StreamSink,
        chunk: bytes::Bytes,
    ) -> Result<(), crate::race_sink::StreamSinkError> {
        const MAX_PRE_TOKEN_BUFFERED: usize = 16;
        if chunk.is_empty() {
            return Ok(());
        }
        if !self.meaningful_token_sent {
            if crate::sse::sse_chunk_is_comment_only(&chunk) {
                return Ok(());
            }
            if !crate::sse::sse_chunk_has_meaningful_token_for_format(&chunk, sink.client_format())
            {
                if self.pre_token_buf.len() >= MAX_PRE_TOKEN_BUFFERED {
                    self.pre_token_buf.pop_front();
                }
                self.pre_token_buf.push_back(chunk);
                return Ok(());
            }
            self.meaningful_token_sent = true;
            while let Some(buffered) = self.pre_token_buf.pop_front() {
                sink.send(buffered).await?;
            }
        }
        sink.send(chunk).await
    }

    pub(crate) fn make_failure_context<'c>(
        &'c mut self,
        ctx: &'c StreamContext<'_>,
    ) -> crate::dispatcher::StreamFailureContext<'c> {
        crate::dispatcher::StreamFailureContext {
            proxy_url: ctx.proxy_url.clone(),
            proxy_status: ctx.proxy_status.clone(),
            req: ctx.req.to_owned(),
            combo: ctx.combo,
            target: ctx.target,
            attempt: ctx.attempt,
            race_size: ctx.race_size,
            started: ctx.started,
            model: ctx.model,
            connect_ms: ctx.connect_and_send_ms,
            ttft_ms: self.ttft_ms,
            trace_id: ctx.trace_id.to_string(),
            acc: self.acc.as_mut(),
            chunk_id: ctx.chunk_id,
            created: ctx.created,
            model_name: ctx.model_name,
        }
    }
}
