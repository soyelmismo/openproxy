use crate::sse::append_sse_event;
use crate::translation::anthropic::map_finish_reason;
use crate::translation::types::{AnthropicResponse, AnthropicUsage};
use bytes::{Bytes, BytesMut};
use futures_util::stream::Stream;
use openproxy_types::ResultExt;
use openproxy_types::error::Result;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use std::pin::Pin;
use std::task::{Context, Poll};

const FLAG_STARTED: u8 = 1 << 0;
const FLAG_FINISHED: u8 = 1 << 1;
const FLAG_IN_TEXT_BLOCK: u8 = 1 << 2;
const FLAG_IN_TOOL_BLOCK: u8 = 1 << 3;
const FLAG_IN_ERROR_EVENT: u8 = 1 << 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
enum PendingStopReason {
    None,
    EndTurn,
    MaxTokens,
    ToolUse,
    Refusal,
}

impl PendingStopReason {
    #[inline]
    fn from_openai(finish_reason: &str) -> Self {
        match finish_reason {
            "length" => Self::MaxTokens,
            "tool_calls" | "function_call" => Self::ToolUse,
            "content_filter" => Self::Refusal,
            _ => Self::EndTurn,
        }
    }

    #[inline]
    fn as_anthropic_str(self) -> &'static str {
        match self {
            Self::MaxTokens => "max_tokens",
            Self::ToolUse => "tool_use",
            Self::Refusal => "refusal",
            Self::None | Self::EndTurn => "end_turn",
        }
    }

    #[inline]
    fn take(&mut self) -> Option<Self> {
        let current = std::mem::replace(self, Self::None);
        (current != Self::None).then_some(current)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AnthropicSseEvent {
    MessageStart {
        message: Box<AnthropicResponse>,
    },
    ContentBlockStart {
        index: u32,
        content_block: serde_json::Value,
    },
    ContentBlockDelta {
        index: u32,
        delta: serde_json::Value,
    },
    ContentBlockStop {
        index: u32,
    },
    MessageDelta {
        delta: serde_json::Value,
        usage: Option<AnthropicUsage>,
    },
    MessageStop,
    Ping,
}

#[path = "sse_wire.rs"]
mod wire;
use wire::{
    BlockStop, ContentBlockDeltaEvent, ContentDelta, EmptyMap, EmptyTextBlock, MessageDeltaBody,
    MessageDeltaEvent, MessageDeltaUsage, MessageStartEvent, MessageStartPayload,
    MessageStartUsage, OpenAiChunk, OpenAiChunkChoice, OpenAiChunkUsage, PromptTokensDetails,
    RoleDelta, TextBlockStart, ThinkingDelta,
};

fn format_sse_chunk<D: Serialize>(
    chunk_id: &str,
    created: u64,
    model: &str,
    delta: D,
    finish_reason: Option<&str>,
    usage: Option<OpenAiChunkUsage>,
) -> String {
    let chunk = OpenAiChunk {
        id: chunk_id,
        object: "chat.completion.chunk",
        created,
        model,
        choices: [OpenAiChunkChoice {
            index: 0,
            delta,
            finish_reason,
        }],
        usage,
    };
    format!(
        "data: {}\n\n",
        serde_json::to_string(&chunk).unwrap_or_else(|_| "{}".to_string())
    )
}

fn build_content_chunk(
    chunk_id: &str,
    created: u64,
    model: &str,
    delta: &serde_json::Value,
) -> Vec<String> {
    let delta_type = delta.get("type").and_then(|v| v.as_str());
    if matches!(
        delta_type,
        Some("thinking_delta" | "thought_delta" | "reasoning_delta")
    ) {
        let thinking = delta
            .get("thinking")
            .or_else(|| delta.get("thought"))
            .or_else(|| delta.get("reasoning"))
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        let d = ThinkingDelta {
            content: "",
            reasoning_content: thinking,
            reasoning: thinking,
        };
        return vec![format_sse_chunk(chunk_id, created, model, d, None, None)];
    }

    let text = delta
        .get("text")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    vec![format_sse_chunk(
        chunk_id,
        created,
        model,
        ContentDelta { content: text },
        None,
        None,
    )]
}

fn build_chunk_usage(u: &AnthropicUsage) -> OpenAiChunkUsage {
    let prompt = u
        .input_tokens
        .saturating_add(u.cache_read_input_tokens.unwrap_or(0))
        .saturating_add(u.cache_creation_input_tokens.unwrap_or(0));
    let completion = u.output_tokens;
    OpenAiChunkUsage {
        prompt_tokens: prompt,
        completion_tokens: completion,
        total_tokens: prompt.saturating_add(completion),
        prompt_tokens_details: u
            .cache_read_input_tokens
            .map(|cached_tokens| PromptTokensDetails { cached_tokens }),
    }
}

pub use anthropic_sse_event_to_openai_chunks as anthropic_sse_to_openai_chunks;

pub fn anthropic_sse_event_to_openai_chunks(
    event: &AnthropicSseEvent,
    chunk_id: &str,
    created: u64,
    model: &str,
) -> Vec<String> {
    match event {
        AnthropicSseEvent::Ping
        | AnthropicSseEvent::ContentBlockStart { .. }
        | AnthropicSseEvent::ContentBlockStop { .. } => Vec::new(),
        AnthropicSseEvent::MessageStart { .. } => vec![format_sse_chunk(
            chunk_id,
            created,
            model,
            RoleDelta { role: "assistant" },
            None,
            None,
        )],
        AnthropicSseEvent::ContentBlockDelta { delta, .. } => {
            build_content_chunk(chunk_id, created, model, delta)
        }
        AnthropicSseEvent::MessageDelta { delta, usage } => {
            let stop = delta
                .get("stop_reason")
                .and_then(|v| v.as_str())
                .map(map_finish_reason);
            vec![format_sse_chunk(
                chunk_id,
                created,
                model,
                EmptyMap {},
                stop.as_deref(),
                usage.as_ref().map(build_chunk_usage),
            )]
        }
        AnthropicSseEvent::MessageStop => vec![
            format_sse_chunk(chunk_id, created, model, EmptyMap {}, Some("stop"), None),
            "data: [DONE]\n\n".to_string(),
        ],
    }
}

fn is_ping_payload(payload: &str) -> Result<bool> {
    #[derive(Deserialize)]
    struct TypeProbe<'a> {
        #[serde(borrow)]
        r#type: Option<std::borrow::Cow<'a, str>>,
    }
    let probe: TypeProbe = serde_json::from_str(payload).ctx_parse("invalid SSE JSON")?;
    Ok(probe.r#type.as_deref() == Some("ping"))
}

/// Parse a raw SSE `data:` line, with or without the `data: ` prefix, into an
/// [`AnthropicSseEvent`].
///
/// `Ok(None)` for lines with nothing to translate (ping, comments, empty
/// payload, non-`data:` lines, the `[DONE]` sentinel).
/// `Err(CoreError::Parse(_))` for malformed JSON that should have been a
/// valid event.
pub fn parse_anthropic_sse_line(line: &str) -> Result<Option<AnthropicSseEvent>> {
    let Some(payload) = crate::sse::parse_sse_data_line(line) else {
        return Ok(None);
    };
    if payload == "[DONE]" || is_ping_payload(payload)? {
        return Ok(None);
    }
    let event: AnthropicSseEvent =
        serde_json::from_str(payload).ctx_parse("invalid Anthropic SSE event")?;
    Ok(Some(event))
}

#[derive(Deserialize)]
struct ErrorPayloadProbe<'a> {
    #[serde(borrow, default)]
    error: Option<&'a RawValue>,
    #[serde(borrow, default)]
    r#type: Option<std::borrow::Cow<'a, str>>,
}

#[derive(Deserialize)]
struct IncomingLineProbe<'a> {
    #[serde(borrow, default)]
    error: Option<&'a RawValue>,
    #[serde(borrow, default)]
    r#type: Option<std::borrow::Cow<'a, str>>,
    #[serde(borrow, default)]
    choices: Option<Vec<OpenAIChoiceProbe<'a>>>,
    #[serde(default)]
    usage: Option<OpenAISseUsageProbe>,
}

pub struct OpenAIToAnthropicSseStream<S> {
    pub inner: S,
    pub message_id: String,
    pub model: String,
    pub block_index: u32,
    pub scratch: BytesMut,
    parser: crate::sse::SseParser,
    out_queue: std::collections::VecDeque<Bytes>,
    output_tokens: u32,
    flags: u8,
    pending_finish_reason: PendingStopReason,
    current_tool_id: Option<String>,
    current_tool_index: Option<u32>,
}

impl<S> OpenAIToAnthropicSseStream<S> {
    pub fn new(inner: S, message_id: String, model: String) -> Self {
        Self {
            inner,
            message_id,
            model,
            block_index: 0,
            scratch: BytesMut::new(),
            parser: crate::sse::SseParser::new(crate::sse::MAX_SSE_LINE_BYTES),
            out_queue: std::collections::VecDeque::new(),
            output_tokens: 0,
            flags: 0,
            pending_finish_reason: PendingStopReason::None,
            current_tool_id: None,
            current_tool_index: None,
        }
    }

    #[inline]
    fn has_started(&self) -> bool {
        self.flags & FLAG_STARTED != 0
    }
    #[inline]
    fn has_finished(&self) -> bool {
        self.flags & FLAG_FINISHED != 0
    }
    #[inline]
    fn in_text_block(&self) -> bool {
        self.flags & FLAG_IN_TEXT_BLOCK != 0
    }
    #[inline]
    fn in_tool_block(&self) -> bool {
        self.flags & FLAG_IN_TOOL_BLOCK != 0
    }
    #[inline]
    fn in_error_event(&self) -> bool {
        self.flags & FLAG_IN_ERROR_EVENT != 0
    }

    fn emit_block_stop(&self, out: &mut BytesMut) {
        let ev = BlockStop {
            r#type: "content_block_stop",
            index: self.block_index,
        };
        append_sse_event(out, "content_block_stop", &ev);
    }

    fn emit_text_block_start(&self, out: &mut BytesMut) {
        let ev = TextBlockStart {
            r#type: "content_block_start",
            index: self.block_index,
            content_block: EmptyTextBlock {
                r#type: "text",
                text: "",
            },
        };
        append_sse_event(out, "content_block_start", &ev);
    }

    fn emit_message_start(&mut self, out: &mut BytesMut) {
        if self.has_started() {
            return;
        }
        self.flags |= FLAG_STARTED;
        let start_event = MessageStartEvent {
            r#type: "message_start",
            message: MessageStartPayload {
                id: &self.message_id,
                r#type: "message",
                role: "assistant",
                model: &self.model,
                content: [],
                stop_reason: None,
                stop_sequence: None,
                usage: MessageStartUsage {
                    input_tokens: 0,
                    output_tokens: 0,
                },
            },
        };
        append_sse_event(out, "message_start", &start_event);
        self.flags |= FLAG_IN_TEXT_BLOCK;
        self.block_index = 0;
        self.emit_text_block_start(out);
    }

    fn handle_content_delta(&mut self, content: &str, out: &mut BytesMut) {
        #[derive(Serialize)]
        struct TextDelta<'a> {
            r#type: &'static str,
            text: &'a str,
        }
        if content.is_empty() {
            return;
        }
        if self.in_tool_block() {
            self.emit_block_stop(out);
            self.flags &= !FLAG_IN_TOOL_BLOCK;
            self.block_index += 1;
        }
        if !self.in_text_block() {
            self.flags |= FLAG_IN_TEXT_BLOCK;
            self.emit_text_block_start(out);
        }
        let ev = ContentBlockDeltaEvent {
            r#type: "content_block_delta",
            index: self.block_index,
            delta: TextDelta {
                r#type: "text_delta",
                text: content,
            },
        };
        append_sse_event(out, "content_block_delta", &ev);
    }

    fn transition_tool_block(&mut self, id: &str, name: &str, out: &mut BytesMut) {
        #[derive(Serialize)]
        struct ToolUseBlock<'a> {
            r#type: &'static str,
            id: &'a str,
            name: &'a str,
            input: EmptyMap,
        }
        if self.in_text_block() || self.in_tool_block() {
            self.emit_block_stop(out);
            self.flags &= !FLAG_IN_TEXT_BLOCK;
            self.block_index += 1;
        }
        self.flags |= FLAG_IN_TOOL_BLOCK;
        let ev = TextBlockStart {
            r#type: "content_block_start",
            index: self.block_index,
            content_block: ToolUseBlock {
                r#type: "tool_use",
                id,
                name,
                input: EmptyMap {},
            },
        };
        append_sse_event(out, "content_block_start", &ev);
    }

    fn append_tool_call_arguments_delta(&self, args: &str, out: &mut BytesMut) {
        #[derive(Serialize)]
        struct InputJsonDelta<'a> {
            r#type: &'static str,
            partial_json: &'a str,
        }
        let ev = ContentBlockDeltaEvent {
            r#type: "content_block_delta",
            index: self.block_index,
            delta: InputJsonDelta {
                r#type: "input_json_delta",
                partial_json: args,
            },
        };
        append_sse_event(out, "content_block_delta", &ev);
    }

    fn handle_tool_call_item(&mut self, tc: &OpenAIToolCallProbe<'_>, out: &mut BytesMut) {
        let non_empty_id = tc.id.as_deref().filter(|id| !id.is_empty());
        let index_changed = tc.index.is_some() && tc.index != self.current_tool_index;
        let id_changed = non_empty_id.is_some() && non_empty_id != self.current_tool_id.as_deref();
        let name = tc
            .function
            .as_ref()
            .and_then(|f| f.name.as_deref())
            .unwrap_or_default();

        let args = tc
            .function
            .as_ref()
            .and_then(|f| f.arguments.as_deref())
            .filter(|a| !a.is_empty());
        let needs_new_block = (!self.in_tool_block()
            && (non_empty_id.is_some()
                || !name.is_empty()
                || tc.index.is_some()
                || args.is_some()))
            || (self.in_tool_block() && (index_changed || id_changed));

        if needs_new_block {
            let owned_id = match non_empty_id {
                Some(id) => id.to_string(),
                None => format!("toolu_{}_{}", self.message_id, self.block_index),
            };
            self.transition_tool_block(&owned_id, name, out);
            self.current_tool_id = Some(owned_id);
            self.current_tool_index = tc.index;
        }
        if let Some(args) = args {
            self.append_tool_call_arguments_delta(args, out);
        }
    }

    fn handle_finish_reason(&mut self, stop: PendingStopReason, out: &mut BytesMut) {
        if self.has_finished() {
            return;
        }
        self.flags |= FLAG_FINISHED;
        if self.in_text_block() || self.in_tool_block() {
            self.emit_block_stop(out);
        }
        let msg_delta = MessageDeltaEvent {
            r#type: "message_delta",
            delta: MessageDeltaBody {
                stop_reason: stop.as_anthropic_str(),
            },
            usage: MessageDeltaUsage {
                output_tokens: self.output_tokens,
            },
        };
        append_sse_event(out, "message_delta", &msg_delta);
        out.extend_from_slice(b"event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n");
    }

    fn process_openai_probe(&mut self, v: OpenAISseProbe<'_>, out: &mut BytesMut) {
        let has_usage = v.usage.is_some();
        if let Some(u) = &v.usage {
            let out_toks = u.completion_tokens.or(u.output_tokens).unwrap_or(0);
            if out_toks > self.output_tokens {
                self.output_tokens = out_toks;
            }
        }
        self.emit_message_start(out);
        if has_usage && let Some(pending) = self.pending_finish_reason.take() {
            self.handle_finish_reason(pending, out);
            return;
        }
        let Some(first) = v.choices.as_ref().and_then(|c| c.first()) else {
            return;
        };
        if let Some(delta) = &first.delta {
            if let Some(content) = delta.content.as_deref() {
                self.handle_content_delta(content, out);
            }
            if let Some(tool_calls) = &delta.tool_calls {
                for tc in tool_calls {
                    self.handle_tool_call_item(tc, out);
                }
            }
        }
        if let Some(finish_reason) = first.finish_reason.as_deref() {
            let stop = PendingStopReason::from_openai(finish_reason);
            if has_usage {
                self.handle_finish_reason(stop, out);
            } else {
                self.pending_finish_reason = stop;
            }
        }
    }

    #[inline]
    fn is_error_fields(error: Option<&RawValue>, r#type: Option<&str>) -> bool {
        error.is_some_and(|raw| raw.get().trim() != "null") || r#type == Some("error")
    }

    fn is_error_payload(payload: &str) -> bool {
        if !payload.starts_with('{')
            || (!payload.contains("\"error\"") && !payload.contains("\"type\""))
        {
            return false;
        }
        serde_json::from_str::<ErrorPayloadProbe<'_>>(payload)
            .is_ok_and(|p| Self::is_error_fields(p.error, p.r#type.as_deref()))
    }

    fn push_raw_frame(&mut self, prefix: &[u8], body: &str) {
        let mut b = BytesMut::with_capacity(prefix.len() + body.len() + 2);
        b.extend_from_slice(prefix);
        b.extend_from_slice(body.as_bytes());
        b.extend_from_slice(b"\n\n");
        self.out_queue.push_back(b.freeze());
    }

    fn push_error_event(&mut self, payload: &str) {
        self.flags = (self.flags & !FLAG_IN_ERROR_EVENT) | FLAG_FINISHED;
        self.push_raw_frame(b"event: error\ndata: ", payload);
    }

    fn with_scratch(&mut self, f: impl FnOnce(&mut Self, &mut BytesMut)) {
        self.scratch.clear();
        let mut out = std::mem::take(&mut self.scratch);
        f(self, &mut out);
        let frozen = out.split().freeze();
        self.scratch = if out.capacity() > 16_384 {
            BytesMut::new()
        } else {
            out
        };
        if !frozen.is_empty() {
            self.out_queue.push_back(frozen);
        }
    }

    fn process_line_bytes(&mut self, line: &[u8]) {
        let Ok(s) = std::str::from_utf8(line) else {
            return;
        };
        let trimmed = s.trim();
        if trimmed.is_empty() {
            self.flags &= !FLAG_IN_ERROR_EVENT;
            return;
        }
        if trimmed.starts_with(": keep-alive") {
            self.push_raw_frame(b"", trimmed);
            return;
        }
        if trimmed.starts_with("event: error") {
            self.flags |= FLAG_IN_ERROR_EVENT;
            return;
        }
        let Some(rest) = trimmed.strip_prefix("data:") else {
            return;
        };
        let payload = rest.trim();
        if self.in_error_event() {
            self.push_error_event(payload);
            return;
        }
        if payload == "[DONE]" {
            self.emit_finish_if_needed();
            return;
        }
        if payload.is_empty() {
            return;
        }
        let may_be_error = payload.starts_with('{')
            && (payload.contains("\"error\"") || payload.contains("\"type\""));
        if may_be_error {
            match serde_json::from_str::<IncomingLineProbe<'_>>(payload) {
                Ok(probe) if Self::is_error_fields(probe.error, probe.r#type.as_deref()) => {
                    self.push_error_event(payload);
                }
                Ok(probe) => {
                    let v = OpenAISseProbe {
                        choices: probe.choices,
                        usage: probe.usage,
                    };
                    self.with_scratch(|this, out| this.process_openai_probe(v, out));
                }
                Err(_) if Self::is_error_payload(payload) => self.push_error_event(payload),
                Err(_) => {}
            }
        } else if let Ok(v) = serde_json::from_slice::<OpenAISseProbe<'_>>(payload.as_bytes()) {
            self.with_scratch(|this, out| this.process_openai_probe(v, out));
        }
    }

    fn emit_finish_if_needed(&mut self) {
        if self.has_started() && !self.has_finished() {
            let reason = self
                .pending_finish_reason
                .take()
                .unwrap_or(PendingStopReason::EndTurn);
            self.with_scratch(|this, out| this.handle_finish_reason(reason, out));
        }
    }

    fn process_incoming_chunk(&mut self, chunk: Bytes) {
        if self.parser.push_bytes(chunk).is_err() {
            return;
        }
        while let Some(line) = self.parser.next_line() {
            self.process_line_bytes(&line);
        }
    }
}

impl<S: Stream<Item = Bytes> + Unpin> Stream for OpenAIToAnthropicSseStream<S> {
    type Item = std::result::Result<Bytes, std::convert::Infallible>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        loop {
            if let Some(out) = this.out_queue.pop_front() {
                return Poll::Ready(Some(Ok(out)));
            }
            match Pin::new(&mut this.inner).poll_next(cx) {
                Poll::Ready(Some(chunk)) => this.process_incoming_chunk(chunk),
                Poll::Ready(None) => {
                    if !this.parser.remaining_bytes().is_empty() {
                        this.process_incoming_chunk(Bytes::from_static(b"\n"));
                    }
                    this.emit_finish_if_needed();
                    if let Some(out) = this.out_queue.pop_front() {
                        return Poll::Ready(Some(Ok(out)));
                    }
                    return Poll::Ready(None);
                }
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct OpenAISseUsageProbe {
    #[serde(default)]
    pub completion_tokens: Option<u32>,
    #[serde(default)]
    pub output_tokens: Option<u32>,
}
#[derive(Debug, Clone, Deserialize)]
pub struct OpenAISseProbe<'a> {
    #[serde(borrow)]
    pub choices: Option<Vec<OpenAIChoiceProbe<'a>>>,
    #[serde(default)]
    pub usage: Option<OpenAISseUsageProbe>,
}
#[derive(Debug, Clone, Deserialize)]
pub struct OpenAIChoiceProbe<'a> {
    #[serde(borrow)]
    pub delta: Option<OpenAIDeltaProbe<'a>>,
    #[serde(borrow)]
    pub finish_reason: Option<std::borrow::Cow<'a, str>>,
}
#[derive(Debug, Clone, Deserialize)]
pub struct OpenAIDeltaProbe<'a> {
    #[serde(borrow)]
    pub content: Option<std::borrow::Cow<'a, str>>,
    #[serde(borrow)]
    pub tool_calls: Option<Vec<OpenAIToolCallProbe<'a>>>,
}
#[derive(Debug, Clone, Deserialize)]
pub struct OpenAIToolCallProbe<'a> {
    #[serde(default)]
    pub index: Option<u32>,
    #[serde(borrow)]
    pub id: Option<std::borrow::Cow<'a, str>>,
    #[serde(borrow)]
    pub function: Option<OpenAIFunctionCallProbe<'a>>,
}
#[derive(Debug, Clone, Deserialize)]
pub struct OpenAIFunctionCallProbe<'a> {
    #[serde(borrow)]
    pub name: Option<std::borrow::Cow<'a, str>>,
    #[serde(borrow)]
    pub arguments: Option<std::borrow::Cow<'a, str>>,
}

#[cfg(test)]
#[path = "../../tests/unit/translation__sse__wave4_tool_continuity_tests.rs"]
mod wave4_tool_continuity_tests;
