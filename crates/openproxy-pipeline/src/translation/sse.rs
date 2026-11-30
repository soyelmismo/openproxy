use crate::sse::{append_sse_event, format_sse_line};
use crate::translation::anthropic::map_finish_reason;
use crate::translation::types::{AnthropicResponse, AnthropicUsage};
use bytes::{Bytes, BytesMut};
use futures_util::stream::Stream;
use openproxy_types::ResultExt;
use openproxy_types::error::Result;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::pin::Pin;
use std::task::{Context, Poll};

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

fn build_role_chunk(chunk_id: &str, created: u64, model: &str) -> Vec<String> {
    let chunk = serde_json::json!({
        "id": chunk_id,
        "object": "chat.completion.chunk",
        "created": created,
        "model": model,
        "choices": [{
            "index": 0,
            "delta": { "role": "assistant" },
            "finish_reason": serde_json::Value::Null
        }]
    });
    vec![format_sse_line(&chunk)]
}

fn build_content_chunk(
    chunk_id: &str,
    created: u64,
    model: &str,
    delta: &serde_json::Value,
) -> Vec<String> {
    let delta_type = delta.get("type").and_then(|v| v.as_str());
    if delta_type == Some("thinking_delta")
        || delta_type == Some("thought_delta")
        || delta_type == Some("reasoning_delta")
    {
        let thinking = delta
            .get("thinking")
            .or_else(|| delta.get("thought"))
            .or_else(|| delta.get("reasoning"))
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        let chunk = serde_json::json!({
            "id": chunk_id,
            "object": "chat.completion.chunk",
            "created": created,
            "model": model,
            "choices": [{
                "index": 0,
                "delta": {
                    "content": "",
                    "reasoning_content": thinking,
                    "reasoning": thinking
                },
                "finish_reason": serde_json::Value::Null
            }]
        });
        return vec![format_sse_line(&chunk)];
    }

    let text = delta
        .get("text")
        .and_then(|v| v.as_str())
        .unwrap_or_default();

    let chunk = serde_json::json!({
        "id": chunk_id,
        "object": "chat.completion.chunk",
        "created": created,
        "model": model,
        "choices": [{
            "index": 0,
            "delta": { "content": text },
            "finish_reason": serde_json::Value::Null
        }]
    });
    vec![format_sse_line(&chunk)]
}

fn build_usage_json(u: &AnthropicUsage) -> serde_json::Value {
    let cache_read = u.cache_read_input_tokens.unwrap_or(0);
    let cache_creation = u.cache_creation_input_tokens.unwrap_or(0);
    let prompt = u
        .input_tokens
        .saturating_add(cache_read)
        .saturating_add(cache_creation);
    let completion = u.output_tokens;
    let total = prompt.saturating_add(completion);

    let mut usage_json = serde_json::json!({
        "prompt_tokens": prompt,
        "completion_tokens": completion,
        "total_tokens": total,
    });
    if let Some(cached) = u.cache_read_input_tokens {
        usage_json["prompt_tokens_details"] = serde_json::json!({
            "cached_tokens": cached
        });
    }
    usage_json
}

fn build_message_delta_chunk(
    chunk_id: &str,
    created: u64,
    model: &str,
    delta: &serde_json::Value,
    usage: Option<&AnthropicUsage>,
) -> Vec<String> {
    let stop_reason = delta
        .get("stop_reason")
        .and_then(|v| v.as_str())
        .map(map_finish_reason);

    let choice = match stop_reason {
        Some(reason) => json!({
            "index": 0,
            "delta": {},
            "finish_reason": reason,
        }),
        None => json!({
            "index": 0,
            "delta": {},
            "finish_reason": serde_json::Value::Null,
        }),
    };

    let mut chunk = serde_json::json!({
        "id": chunk_id,
        "object": "chat.completion.chunk",
        "created": created,
        "model": model,
        "choices": [choice],
    });

    if let Some(u) = usage {
        chunk["usage"] = build_usage_json(u);
    }

    vec![format_sse_line(&chunk)]
}

fn build_message_stop_chunks(chunk_id: &str, created: u64, model: &str) -> Vec<String> {
    let chunk = serde_json::json!({
        "id": chunk_id,
        "object": "chat.completion.chunk",
        "created": created,
        "model": model,
        "choices": [{
            "index": 0,
            "delta": {},
            "finish_reason": "stop",
        }],
    });
    vec![format_sse_line(&chunk), "data: [DONE]\n\n".to_string()]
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
        AnthropicSseEvent::MessageStart { .. } => build_role_chunk(chunk_id, created, model),
        AnthropicSseEvent::ContentBlockDelta { delta, .. } => {
            build_content_chunk(chunk_id, created, model, delta)
        }
        AnthropicSseEvent::MessageDelta { delta, usage } => {
            build_message_delta_chunk(chunk_id, created, model, delta, usage.as_ref())
        }
        AnthropicSseEvent::MessageStop => build_message_stop_chunks(chunk_id, created, model),
    }
}

fn is_ping_payload(payload: &str) -> Result<bool> {
    #[derive(serde::Deserialize)]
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

pub struct OpenAIToAnthropicSseStream<S> {
    pub inner: S,
    pub has_started: bool,
    pub has_finished: bool,
    pub message_id: String,
    pub model: String,
    pub block_index: u32,
    pub in_text_block: bool,
    pub in_tool_block: bool,
    pub scratch: BytesMut,
    parser: crate::sse::SseParser,
    out_queue: std::collections::VecDeque<Bytes>,
    output_tokens: u32,
    pending_finish_reason: Option<String>,
    in_error_event: bool,
    current_tool_id: Option<String>,
    current_tool_index: Option<u32>,
}

impl<S> OpenAIToAnthropicSseStream<S> {
    pub fn new(inner: S, message_id: String, model: String) -> Self {
        Self {
            inner,
            has_started: false,
            has_finished: false,
            message_id,
            model,
            block_index: 0,
            in_text_block: false,
            in_tool_block: false,
            scratch: BytesMut::new(),
            parser: crate::sse::SseParser::new(crate::sse::MAX_SSE_LINE_BYTES),
            out_queue: std::collections::VecDeque::new(),
            output_tokens: 0,
            pending_finish_reason: None,
            in_error_event: false,
            current_tool_id: None,
            current_tool_index: None,
        }
    }

    fn emit_message_start(&mut self, out: &mut BytesMut) {
        if self.has_started {
            return;
        }
        self.has_started = true;
        let start_event = serde_json::json!({
            "type": "message_start",
            "message": {
                "id": self.message_id,
                "type": "message",
                "role": "assistant",
                "model": self.model,
                "content": [],
                "stop_reason": null,
                "stop_sequence": null,
                "usage": {"input_tokens": 0, "output_tokens": 0}
            }
        });
        append_sse_event(out, "message_start", &start_event);

        self.in_text_block = true;
        self.block_index = 0;
        let block_start = serde_json::json!({
            "type": "content_block_start",
            "index": self.block_index,
            "content_block": {"type": "text", "text": ""}
        });
        append_sse_event(out, "content_block_start", &block_start);
    }

    fn handle_content_delta(&mut self, content: &str, out: &mut BytesMut) {
        #[derive(Serialize)]
        struct BlockStop {
            r#type: &'static str,
            index: u32,
        }
        #[derive(Serialize)]
        struct EmptyTextBlock {
            r#type: &'static str,
            text: &'static str,
        }
        #[derive(Serialize)]
        struct TextBlockStart {
            r#type: &'static str,
            index: u32,
            content_block: EmptyTextBlock,
        }
        #[derive(Serialize)]
        struct TextDelta<'a> {
            r#type: &'static str,
            text: &'a str,
        }
        #[derive(Serialize)]
        struct TextDeltaEvent<'a> {
            r#type: &'static str,
            index: u32,
            delta: TextDelta<'a>,
        }

        if content.is_empty() {
            return;
        }
        if self.in_tool_block {
            append_sse_event(
                out,
                "content_block_stop",
                &BlockStop {
                    r#type: "content_block_stop",
                    index: self.block_index,
                },
            );
            self.in_tool_block = false;
            self.block_index += 1;
        }
        if !self.in_text_block {
            self.in_text_block = true;
            append_sse_event(
                out,
                "content_block_start",
                &TextBlockStart {
                    r#type: "content_block_start",
                    index: self.block_index,
                    content_block: EmptyTextBlock {
                        r#type: "text",
                        text: "",
                    },
                },
            );
        }
        append_sse_event(
            out,
            "content_block_delta",
            &TextDeltaEvent {
                r#type: "content_block_delta",
                index: self.block_index,
                delta: TextDelta {
                    r#type: "text_delta",
                    text: content,
                },
            },
        );
    }

    fn transition_tool_block(&mut self, id: &str, name: &str, out: &mut BytesMut) {
        #[derive(Serialize)]
        struct BlockStop {
            r#type: &'static str,
            index: u32,
        }
        #[derive(Serialize)]
        struct EmptyMap {}
        #[derive(Serialize)]
        struct ToolUseBlock<'a> {
            r#type: &'static str,
            id: &'a str,
            name: &'a str,
            input: EmptyMap,
        }
        #[derive(Serialize)]
        struct ToolBlockStart<'a> {
            r#type: &'static str,
            index: u32,
            content_block: ToolUseBlock<'a>,
        }

        if self.in_text_block || self.in_tool_block {
            append_sse_event(
                out,
                "content_block_stop",
                &BlockStop {
                    r#type: "content_block_stop",
                    index: self.block_index,
                },
            );
            self.in_text_block = false;
            self.block_index += 1;
        }
        self.in_tool_block = true;
        append_sse_event(
            out,
            "content_block_start",
            &ToolBlockStart {
                r#type: "content_block_start",
                index: self.block_index,
                content_block: ToolUseBlock {
                    r#type: "tool_use",
                    id,
                    name,
                    input: EmptyMap {},
                },
            },
        );
    }

    fn append_tool_call_arguments_delta(&self, args: &str, out: &mut BytesMut) {
        #[derive(Serialize)]
        struct InputJsonDelta<'a> {
            r#type: &'static str,
            partial_json: &'a str,
        }
        #[derive(Serialize)]
        struct InputJsonDeltaEvent<'a> {
            r#type: &'static str,
            index: u32,
            delta: InputJsonDelta<'a>,
        }
        append_sse_event(
            out,
            "content_block_delta",
            &InputJsonDeltaEvent {
                r#type: "content_block_delta",
                index: self.block_index,
                delta: InputJsonDelta {
                    r#type: "input_json_delta",
                    partial_json: args,
                },
            },
        );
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

        if !self.in_tool_block && (non_empty_id.is_some() || !name.is_empty() || tc.index.is_some())
            || (self.in_tool_block && (index_changed || id_changed))
        {
            let synthetic_id;
            let effective_id = match non_empty_id {
                Some(id) => id,
                None => {
                    synthetic_id = format!("toolu_{}_{}", self.message_id, self.block_index);
                    &synthetic_id
                }
            };
            self.transition_tool_block(effective_id, name, out);
            self.current_tool_id = Some(effective_id.to_string());
            self.current_tool_index = tc.index;
        }

        if let Some(func) = &tc.function
            && let Some(args) = &func.arguments
            && !args.is_empty()
        {
            if !self.in_tool_block {
                let synthetic_id = format!("toolu_{}_{}", self.message_id, self.block_index);
                self.transition_tool_block(&synthetic_id, name, out);
                self.current_tool_id = Some(synthetic_id);
                self.current_tool_index = tc.index;
            }
            self.append_tool_call_arguments_delta(args, out);
        }
    }

    fn handle_finish_reason(&mut self, finish_reason: &str, out: &mut BytesMut) {
        if self.has_finished {
            return;
        }
        self.has_finished = true;

        if self.in_text_block || self.in_tool_block {
            let stop = serde_json::json!({
                "type": "content_block_stop",
                "index": self.block_index
            });
            append_sse_event(out, "content_block_stop", &stop);
        }

        let anthropic_stop = match finish_reason {
            "length" => "max_tokens",
            "tool_calls" | "function_call" => "tool_use",
            "content_filter" => "refusal",
            _ => "end_turn",
        };

        let msg_delta = serde_json::json!({
            "type": "message_delta",
            "delta": {"stop_reason": anthropic_stop},
            "usage": {"output_tokens": self.output_tokens}
        });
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
            self.handle_finish_reason(&pending, out);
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
            if has_usage {
                self.handle_finish_reason(finish_reason, out);
            } else {
                self.pending_finish_reason = Some(finish_reason.to_string());
            }
        }
    }

    fn is_error_payload(payload: &str) -> bool {
        #[derive(Deserialize)]
        struct ErrorPayloadProbe<'a> {
            #[serde(default)]
            error: Option<serde_json::Value>,
            #[serde(borrow, default)]
            r#type: Option<std::borrow::Cow<'a, str>>,
        }
        if !payload.starts_with('{')
            || (!payload.contains("\"error\"") && !payload.contains("\"type\""))
        {
            return false;
        }
        let Ok(probe) = serde_json::from_str::<ErrorPayloadProbe<'_>>(payload) else {
            return false;
        };
        probe.error.is_some_and(|e| !e.is_null()) || probe.r#type.as_deref() == Some("error")
    }

    fn process_line_bytes(&mut self, line: &[u8]) {
        let Ok(s) = std::str::from_utf8(line) else {
            return;
        };
        let trimmed = s.trim();
        if trimmed.is_empty() {
            self.in_error_event = false;
            return;
        }
        if trimmed.starts_with(": keep-alive") {
            let mut b = BytesMut::with_capacity(trimmed.len() + 2);
            b.extend_from_slice(trimmed.as_bytes());
            b.extend_from_slice(b"\n\n");
            self.out_queue.push_back(b.freeze());
            return;
        }
        if trimmed.starts_with("event: error") {
            self.in_error_event = true;
            return;
        }
        let Some(rest) = trimmed.strip_prefix("data:") else {
            return;
        };
        let payload = rest.trim();
        if self.in_error_event || Self::is_error_payload(payload) {
            self.in_error_event = false;
            self.has_finished = true;
            let mut b = BytesMut::with_capacity(payload.len() + 24);
            b.extend_from_slice(b"event: error\ndata: ");
            b.extend_from_slice(payload.as_bytes());
            b.extend_from_slice(b"\n\n");
            self.out_queue.push_back(b.freeze());
            return;
        }
        if payload == "[DONE]" {
            self.emit_finish_if_needed();
        } else if !payload.is_empty()
            && let Ok(v) = serde_json::from_slice::<OpenAISseProbe<'_>>(payload.as_bytes())
        {
            self.scratch.clear();
            let mut out = std::mem::take(&mut self.scratch);
            self.process_openai_probe(v, &mut out);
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
    }

    fn emit_finish_if_needed(&mut self) {
        if self.has_started && !self.has_finished {
            self.scratch.clear();
            let mut out = std::mem::take(&mut self.scratch);
            let reason = self
                .pending_finish_reason
                .take()
                .unwrap_or_else(|| "stop".to_string());
            self.handle_finish_reason(&reason, &mut out);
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
                Poll::Ready(Some(chunk)) => {
                    this.process_incoming_chunk(chunk);
                }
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
