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
use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::Instant;

const FLAG_DONE_SENT: u8 = 1 << 0;
const FLAG_MEANINGFUL_TOKEN_SENT: u8 = 1 << 1;
const FLAG_REASONING_FIRST_LOGGED: u8 = 1 << 2;
const FLAG_ZDR: u8 = 1 << 3;

static FINDER_CONTENT: LazyLock<memchr::memmem::Finder<'static>> =
    LazyLock::new(|| memchr::memmem::Finder::new(b"\"content\""));
static FINDER_REASONING_CONTENT: LazyLock<memchr::memmem::Finder<'static>> =
    LazyLock::new(|| memchr::memmem::Finder::new(b"\"reasoning_content\""));
static FINDER_ARGUMENTS: LazyLock<memchr::memmem::Finder<'static>> =
    LazyLock::new(|| memchr::memmem::Finder::new(b"\"arguments\""));

macro_rules! format_state_accessor {
    ($fn_name:ident, $variant:ident, $ty:ty) => {
        pub(crate) fn $fn_name(&mut self) -> &mut $ty {
            fn ensure(state: &mut FormatStreamState) -> &mut $ty {
                match state {
                    FormatStreamState::$variant(s) => s,
                    other => {
                        *other = FormatStreamState::$variant(Default::default());
                        ensure(other)
                    }
                }
            }
            let state = self
                .format_state
                .get_or_insert_with(|| Box::new(FormatStreamState::$variant(Default::default())));
            ensure(state.as_mut())
        }
    };
}

#[inline]
fn zeroize_and_clear_opt_string(opt: &mut Option<String>) {
    if let Some(ref mut s) = *opt {
        openproxy_types::zdr::zeroize_string(s);
    }
    *opt = None;
}

/// Lightweight stream accounting used on the hot non-recording, non-Discard
/// path when no full `ResponseAccumulator` is allocated.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct StreamLightCounter {
    pub has_content: bool,
    pub output_bytes: usize,
    pub completion_chars: usize,
}

impl StreamLightCounter {
    #[inline]
    pub fn record_chunk(&mut self, payload: &str, has_content: bool) {
        if has_content {
            self.has_content = true;
        }
        self.output_bytes = self.output_bytes.saturating_add(payload.len());
        let text_len = estimate_delta_text_bytes(payload);
        if text_len > 0 {
            self.has_content = true;
            self.completion_chars = self.completion_chars.saturating_add(text_len);
        } else if has_content {
            self.completion_chars = self.completion_chars.saturating_add(4);
        }
    }
}

/// Fast zero-allocation estimate of generated text bytes inside an OpenAI SSE
/// JSON payload (`content`, `reasoning_content`, `arguments`) for fallback
/// token estimation when `ResponseAccumulator` is disabled.
fn estimate_delta_text_bytes(payload: &str) -> usize {
    let bytes = payload.as_bytes();
    let mut total = 0usize;
    for finder in [
        &*FINDER_CONTENT,
        &*FINDER_REASONING_CONTENT,
        &*FINDER_ARGUMENTS,
    ] {
        let needle_len = finder.needle().len();
        let mut pos = 0usize;
        while let Some(rel) = finder.find(&bytes[pos..]) {
            let mut i = pos + rel + needle_len;
            pos = i;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= bytes.len() || bytes[i] != b':' {
                continue;
            }
            i += 1;
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= bytes.len() || bytes[i] != b'"' {
                continue;
            }
            i += 1;
            let start = i;
            let mut escaped = false;
            while i < bytes.len() {
                let b = bytes[i];
                if escaped {
                    escaped = false;
                } else if b == b'\\' {
                    escaped = true;
                } else if b == b'"' {
                    total = total.saturating_add(i - start);
                    pos = i + 1;
                    break;
                }
                i += 1;
            }
        }
    }
    total
}

/// Format-specific stream translator state, lazily allocated only when the
/// upstream format actually uses it (zero heap allocation for OpenAI,
/// Anthropic, and Gemini streams).
pub(crate) enum FormatStreamState {
    Devin(crate::sse::devin::DevinStreamState),
    Kiro(crate::sse::kiro::KiroStreamState),
    Responses(crate::sse::ResponsesSseState),
    CommandCode(crate::sse::CommandCodeSseState),
}

/// Boxed cold-path wrapper to keep `HashMap` (48 B) out of `StreamingState`.
#[derive(Default)]
pub(crate) struct ToolUseAccMap(pub(crate) HashMap<u32, AnthropicToolUseAccumulator>);

/// Boxed cold-path wrapper to keep `HashMap` (48 B) out of `StreamingState`.
pub(crate) struct ToolNameRestoreMap(pub(crate) HashMap<String, String>);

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
    pub(crate) tool_use_acc: Option<Box<ToolUseAccMap>>,
    pub tool_call_index_counter: u32,
    pub gemini_thought_signature: Option<String>,
    pub current_event_type: Option<String>,
    flags: u8,
    pub light_counter: StreamLightCounter,
    pub pre_token_buf: std::collections::VecDeque<bytes::Bytes>,
    pub acc: Option<Box<ResponseAccumulator>>,
    pub format_state: Option<Box<FormatStreamState>>,
    pub pii_stage: Option<Box<crate::pii::PiiRestorationStage>>,
    pub(crate) tool_name_restore: Option<Box<ToolNameRestoreMap>>,
    /// Contadores metadata-only de razonamiento (hidden thinking). No
    /// alteran streaming: solo observan.
    pub reasoning_progress: reasoning_progress::ReasoningProgress,
    /// Inter-chunk gap telemetry (max/mean, ms) captured when the stream
    /// loop finishes successfully. Recorded on the usage row so the learned
    /// idle-chunk budget (`latency_budget::chunk_budget`) sees only gaps
    /// real streams survived. `None` for failed attempts and unary requests.
    pub max_chunk_gap_ms: Option<u64>,
    pub avg_chunk_gap_ms: Option<u64>,
    pub(crate) delivered_to_client_bytes: usize,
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
    #[cfg(test)]
    pub fn new(needs_accumulator: bool) -> Self {
        Self::new_with_zdr(needs_accumulator, false)
    }

    pub fn new_with_zdr(needs_accumulator: bool, zdr: bool) -> Self {
        Self {
            sse_parser: SseParser::new(crate::sse::MAX_SSE_LINE_BYTES),
            usage: None,
            usage_presence: openproxy_types::UsagePresence::none(),
            client_usage: None,
            upstream_message_id: None,
            ttft_ms: None,
            stop_reason: None,
            normalizer: ReasoningNormalizer::new(),
            tool_use_acc: None,
            tool_call_index_counter: 0,
            gemini_thought_signature: None,
            current_event_type: None,
            flags: if zdr { FLAG_ZDR } else { 0 },
            light_counter: StreamLightCounter::default(),
            pre_token_buf: std::collections::VecDeque::new(),
            acc: needs_accumulator.then(|| Box::new(ResponseAccumulator::new())),
            format_state: None,
            pii_stage: None,
            tool_name_restore: None,
            reasoning_progress: reasoning_progress::ReasoningProgress::default(),
            max_chunk_gap_ms: None,
            avg_chunk_gap_ms: None,
            delivered_to_client_bytes: 0,
        }
    }

    pub(crate) fn tool_use_acc_mut(&mut self) -> &mut HashMap<u32, AnthropicToolUseAccumulator> {
        &mut self
            .tool_use_acc
            .get_or_insert_with(|| Box::new(ToolUseAccMap::default()))
            .0
    }

    pub(crate) fn zeroize_buffers(&mut self) {
        for mut b in self.pre_token_buf.drain(..) {
            let _ = openproxy_types::zdr::zeroize_bytes_if_unique(&mut b);
        }
        self.sse_parser.zeroize_buffer();
        self.normalizer.zeroize_buffers();
        if let Some(ref mut map) = self.tool_use_acc {
            for (_, mut acc) in map.0.drain() {
                openproxy_types::zdr::zeroize_string(&mut acc.id);
                openproxy_types::zdr::zeroize_string(&mut acc.name);
                openproxy_types::zdr::zeroize_string(&mut acc.arguments);
            }
        }
        self.tool_use_acc = None;
        zeroize_and_clear_opt_string(&mut self.gemini_thought_signature);
        zeroize_and_clear_opt_string(&mut self.upstream_message_id);
        zeroize_and_clear_opt_string(&mut self.current_event_type);
        if let Some(ref mut fs) = self.format_state {
            match fs.as_mut() {
                FormatStreamState::Devin(s) => {
                    for (mut id, _) in s.tool_index_by_id.drain() {
                        openproxy_types::zdr::zeroize_string(&mut id);
                    }
                }
                FormatStreamState::Kiro(s) => {
                    for (mut id, _) in s.tool_index_by_id.drain() {
                        openproxy_types::zdr::zeroize_string(&mut id);
                    }
                }
                FormatStreamState::Responses(s) => {
                    for v in &mut s.tool_calls {
                        openproxy_types::zdr::zeroize_json_value(v);
                    }
                    s.tool_calls.clear();
                }
                FormatStreamState::CommandCode(s) => {
                    for id in &mut s.tool_call_ids {
                        openproxy_types::zdr::zeroize_string(id);
                    }
                    s.tool_call_ids.clear();
                    zeroize_and_clear_opt_string(&mut s.last_finish_step_reason);
                }
            }
        }
        if let Some(restore) = self.tool_name_restore.as_deref_mut().map(|m| &mut m.0) {
            openproxy_types::zdr::zeroize_hashmap_strings(restore);
        }
    }

    #[inline]
    pub(crate) fn done_sent(&self) -> bool {
        self.flags & FLAG_DONE_SENT != 0
    }

    #[inline]
    pub(crate) fn set_done_sent(&mut self) {
        self.flags |= FLAG_DONE_SENT;
    }

    #[inline]
    pub(crate) fn meaningful_token_sent(&self) -> bool {
        self.flags & FLAG_MEANINGFUL_TOKEN_SENT != 0
    }

    #[inline]
    pub(crate) fn set_meaningful_token_sent(&mut self) {
        self.flags |= FLAG_MEANINGFUL_TOKEN_SENT;
    }

    #[inline]
    pub(crate) fn reasoning_first_logged(&self) -> bool {
        self.flags & FLAG_REASONING_FIRST_LOGGED != 0
    }

    #[inline]
    pub(crate) fn set_reasoning_first_logged(&mut self) {
        self.flags |= FLAG_REASONING_FIRST_LOGGED;
    }

    #[inline]
    pub(crate) fn is_zdr(&self) -> bool {
        self.flags & FLAG_ZDR != 0
    }

    format_state_accessor!(devin_mut, Devin, crate::sse::devin::DevinStreamState);
    format_state_accessor!(kiro_mut, Kiro, crate::sse::kiro::KiroStreamState);
    format_state_accessor!(responses_sse_mut, Responses, crate::sse::ResponsesSseState);
    format_state_accessor!(
        commandcode_sse_mut,
        CommandCode,
        crate::sse::CommandCodeSseState
    );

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
        let pipeline_result = Box::pin(crate::streaming::pipeline::run_pipeline(
            ctx,
            stream,
            sse_parser,
            &mut processor,
        ))
        .await;
        // One metadata-only record even on timeout, disconnect or early return.
        if let Some(FormatStreamState::Responses(rs)) = processor.state.format_state.as_deref() {
            let rp = &rs.reasoning;
            let timeout_phase = match &pipeline_result {
                Err(CoreError::UpstreamTimeout { phase, .. }) => Some(phase.as_str()),
                _ => None,
            };
            if rp.signals != 0 || timeout_phase.is_some() {
                tracing::info!(
                    request_id = %ctx.req.request_id,
                    trace_id = %ctx.trace_id,
                    target_id = ctx.target.id.0,
                    reasoning_starts = rp.starts,
                    reasoning_ends = rp.ends,
                    reasoning_signals = rp.signals,
                    reasoning_active = rp.active,
                    first_reasoning_ms = ?rp.first.map(|t|t.saturating_duration_since(ctx.started).as_millis() as u64),
                    since_last_reasoning_ms = ?rp.last.map(|t| t.elapsed().as_millis() as u64),
                    normal_idle_ms = ctx.resolved_timeouts.idle_chunk.as_millis() as u64,
                    ceiling_idle_ms = ?rp.idle_ceiling_ms,
                    effective_idle_ms = stream.body_chunk_ms(),
                    timeout_phase = ?timeout_phase,
                    "responses reasoning metadata summary"
                );
            }
        }
        let pipeline_result = pipeline_result?;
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
            && !processor.state.done_sent()
        {
            let fail_ctx = processor.state.make_failure_context(ctx);
            return Ok(ChunkResult::Return(Box::new(
                dispatcher.fail_stream_client_disconnected(fail_ctx).await,
            )));
        }
        Ok(ChunkResult::Break)
    }

    /// Real content/reasoning/tool-call character count delivered to a non-Discard
    /// client sink (100% ZDR-safe: integer counter only, never stores payload text).
    /// Returns `0` when no meaningful token reached a real client sink, avoiding
    /// SSE JSON framing inflation and ensuring `StreamSink::Discard` attempts never
    /// estimate or bill output tokens.
    pub(crate) fn delivered_completion_chars(&self) -> usize {
        if self.meaningful_token_sent() && self.delivered_to_client_bytes > 0 {
            self.light_counter.completion_chars
        } else {
            0
        }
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
        let is_client_sink = !matches!(sink, StreamSink::Discard);
        if !self.meaningful_token_sent() {
            if crate::sse::sse_chunk_is_comment_only(&chunk) {
                return Ok(());
            }
            if !crate::sse::sse_chunk_has_meaningful_token_for_format(&chunk, sink.client_format())
            {
                if self.pre_token_buf.len() >= MAX_PRE_TOKEN_BUFFERED
                    && let Some(mut evicted) = self.pre_token_buf.pop_front()
                    && self.is_zdr()
                {
                    let _ = openproxy_types::zdr::zeroize_bytes_if_unique(&mut evicted);
                }
                self.pre_token_buf.push_back(chunk);
                return Ok(());
            }
            self.set_meaningful_token_sent();
            while let Some(buffered) = self.pre_token_buf.pop_front() {
                let len = buffered.len();
                sink.send(buffered).await?;
                if is_client_sink {
                    self.delivered_to_client_bytes =
                        self.delivered_to_client_bytes.saturating_add(len);
                }
            }
        }
        let len = chunk.len();
        sink.send(chunk).await?;
        if is_client_sink {
            self.delivered_to_client_bytes = self.delivered_to_client_bytes.saturating_add(len);
        }
        Ok(())
    }

    pub(crate) fn make_failure_context<'c>(
        &'c mut self,
        ctx: &'c StreamContext<'_>,
    ) -> crate::dispatcher::StreamFailureContext<'c> {
        let delivered_response_bytes = self.delivered_completion_chars();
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
            acc: self.acc.as_deref_mut(),
            chunk_id: ctx.chunk_id,
            created: ctx.created,
            model_name: ctx.model_name,
            delivered_response_bytes,
        }
    }
}

impl Drop for StreamingState {
    fn drop(&mut self) {
        if self.is_zdr() {
            self.zeroize_buffers();
        }
    }
}
