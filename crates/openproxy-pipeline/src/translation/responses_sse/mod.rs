//! Streaming bridge from internal OpenAI chat completion SSE chunks to OpenAI Responses API SSE events.
//!
//! Emits the OpenAI Responses API streaming event sequence:
//! - `response.created`
//! - `response.output_item.added`
//! - `response.output_text.delta`
//! - `response.reasoning_text.delta`
//! - `response.function_call_arguments.delta`
//! - `response.function_call_arguments.done`
//! - `response.output_item.done`
//! - `response.completed`
//! - `data: [DONE]\n\n`

mod types;
pub use types::*;
use types::{
    InputTokensDetails, OutputItem, OutputItemEvent, OutputTokensDetails, ReasoningDeltaEvent,
    ResponseBody, ResponseErrorBody, ResponseEvent, ResponseFailedBody, ResponsesUsageBody,
    TextContentPart, TextDeltaEvent, ToolArgsDeltaEvent, ToolArgsDoneEvent,
};

#[cfg(test)]
#[path = "../../../tests/unit/translation__responses_sse__tests.rs"]
mod tests;

use crate::sse::{MAX_SSE_LINE_BYTES, SseParser, append_sse_event, parse_sse_data_line};
use bytes::{Bytes, BytesMut};
use futures_util::stream::Stream;
use openproxy_types::OpenAIUsage;
use serde::Serialize;
use std::collections::VecDeque;
use std::num::NonZeroU32;
use std::pin::Pin;
use std::task::{Context, Poll};

const MAX_SCRATCH_CAP: usize = 16_384;
const MAX_ACCUM_BYTES: usize = 4 * 1024 * 1024;
const MAX_TOOL_ARGS_BYTES: usize = 1024 * 1024;

const FLAG_STARTED: u8 = 1 << 0;
const FLAG_COMPLETED: u8 = 1 << 1;
const FLAG_REASONING_DONE: u8 = 1 << 2;
const FLAG_TEXT_DONE: u8 = 1 << 3;

#[inline]
fn encode_output_index(idx: u32) -> Option<NonZeroU32> {
    NonZeroU32::new(idx.saturating_add(1))
}

#[inline]
fn decode_output_index(encoded: Option<NonZeroU32>) -> Option<u32> {
    encoded.map(|v| v.get() - 1)
}

fn flush_scratch_into(scratch: &mut BytesMut, out_queue: &mut VecDeque<Bytes>) {
    out_queue.push_back(scratch.split().freeze());
    if scratch.capacity() > MAX_SCRATCH_CAP {
        *scratch = BytesMut::new();
    }
}

fn emit_event_into<T: Serialize + ?Sized>(
    scratch: &mut BytesMut,
    out_queue: &mut VecDeque<Bytes>,
    event_name: &str,
    payload: &T,
) {
    scratch.clear();
    append_sse_event(scratch, event_name, payload);
    flush_scratch_into(scratch, out_queue);
}

fn emit_output_item_into(
    scratch: &mut BytesMut,
    out_queue: &mut VecDeque<Bytes>,
    event_name: &'static str,
    output_index: u32,
    item: OutputItem<'_>,
) {
    let event = OutputItemEvent {
        r#type: event_name,
        output_index,
        item,
    };
    emit_event_into(scratch, out_queue, event_name, &event);
}

pub struct OpenAIToResponsesSseStream<S> {
    inner: S,
    response_id: String,
    model: String,
    flags: u8,
    reasoning_output_index: Option<NonZeroU32>,
    text_output_index: Option<NonZeroU32>,
    next_output_index: u32,
    accumulated_reasoning: String,
    reasoning_id: String,
    accumulated_text: String,
    message_id: String,
    tool_calls: Vec<StreamToolCall>,
    usage: Option<OpenAIUsage>,
    parser: SseParser,
    scratch: BytesMut,
    out_queue: VecDeque<Bytes>,
}

impl<S> OpenAIToResponsesSseStream<S> {
    pub fn new(inner: S, response_id: String, model: String) -> Self {
        let message_id = format!("msg_{response_id}");
        let reasoning_id = format!("rs_{response_id}");
        Self {
            inner,
            response_id,
            model,
            flags: 0,
            reasoning_output_index: None,
            text_output_index: None,
            next_output_index: 0,
            accumulated_reasoning: String::new(),
            reasoning_id,
            accumulated_text: String::new(),
            message_id,
            tool_calls: Vec::new(),
            usage: None,
            parser: SseParser::new(MAX_SSE_LINE_BYTES),
            scratch: BytesMut::new(),
            out_queue: VecDeque::new(),
        }
    }

    #[inline]
    fn has_flag(&self, flag: u8) -> bool {
        self.flags & flag != 0
    }

    #[inline]
    fn set_flag(&mut self, flag: u8) {
        self.flags |= flag;
    }

    fn flush_scratch(&mut self) {
        flush_scratch_into(&mut self.scratch, &mut self.out_queue);
    }

    fn emit_event<T: Serialize + ?Sized>(&mut self, event_name: &str, payload: &T) {
        emit_event_into(&mut self.scratch, &mut self.out_queue, event_name, payload);
    }

    fn ensure_started(&mut self) {
        if self.has_flag(FLAG_STARTED) {
            return;
        }
        self.set_flag(FLAG_STARTED);
        let start_event = ResponseEvent {
            r#type: "response.created",
            response: ResponseBody {
                id: &self.response_id,
                object: "response",
                status: "in_progress",
                model: &self.model,
                output: &[],
                usage: None,
            },
        };
        emit_event_into(
            &mut self.scratch,
            &mut self.out_queue,
            "response.created",
            &start_event,
        );
    }

    fn close_reasoning(&mut self) {
        if let Some(r_idx) = decode_output_index(self.reasoning_output_index)
            && !self.has_flag(FLAG_REASONING_DONE)
        {
            emit_output_item_into(
                &mut self.scratch,
                &mut self.out_queue,
                "response.output_item.done",
                r_idx,
                OutputItem::reasoning_done(&self.reasoning_id, &self.accumulated_reasoning),
            );
            self.set_flag(FLAG_REASONING_DONE);
        }
    }

    fn close_text(&mut self) {
        if let Some(t_idx) = decode_output_index(self.text_output_index)
            && !self.has_flag(FLAG_TEXT_DONE)
        {
            let content = [TextContentPart {
                r#type: "output_text",
                text: &self.accumulated_text,
            }];
            emit_output_item_into(
                &mut self.scratch,
                &mut self.out_queue,
                "response.output_item.done",
                t_idx,
                OutputItem::message(&self.message_id, "completed", &content),
            );
            self.set_flag(FLAG_TEXT_DONE);
        }
    }

    fn close_tool_calls(&mut self) {
        for tc in &mut self.tool_calls {
            if !tc.done_emitted {
                let out_idx = tc.output_index as u32;
                self.scratch.clear();
                let args_done = ToolArgsDoneEvent {
                    r#type: "response.function_call_arguments.done",
                    output_index: out_idx,
                    call_id: &tc.call_id,
                    arguments: &tc.arguments,
                };
                append_sse_event(
                    &mut self.scratch,
                    "response.function_call_arguments.done",
                    &args_done,
                );
                let item_done = OutputItemEvent {
                    r#type: "response.output_item.done",
                    output_index: out_idx,
                    item: OutputItem::function_call(
                        &tc.call_id,
                        &tc.name,
                        &tc.arguments,
                        "completed",
                    ),
                };
                append_sse_event(&mut self.scratch, "response.output_item.done", &item_done);
                flush_scratch_into(&mut self.scratch, &mut self.out_queue);
                tc.done_emitted = true;
            }
        }
    }

    fn finish(&mut self) {
        if self.has_flag(FLAG_COMPLETED) {
            return;
        }
        self.ensure_started();
        self.close_reasoning();
        self.close_text();
        self.close_tool_calls();

        if self.reasoning_output_index.is_none()
            && self.text_output_index.is_none()
            && self.tool_calls.is_empty()
        {
            self.scratch.clear();
            let add_event = OutputItemEvent {
                r#type: "response.output_item.added",
                output_index: 0,
                item: OutputItem::message(&self.message_id, "in_progress", &[]),
            };
            append_sse_event(&mut self.scratch, "response.output_item.added", &add_event);

            let empty_text = [TextContentPart {
                r#type: "output_text",
                text: "",
            }];
            let done_event = OutputItemEvent {
                r#type: "response.output_item.done",
                output_index: 0,
                item: OutputItem::message(&self.message_id, "completed", &empty_text),
            };
            append_sse_event(&mut self.scratch, "response.output_item.done", &done_event);
            self.flush_scratch();
            self.text_output_index = encode_output_index(0);
            self.set_flag(FLAG_TEXT_DONE);
        }

        let text_content = [TextContentPart {
            r#type: "output_text",
            text: &self.accumulated_text,
        }];
        let mut output_items = Vec::with_capacity(
            usize::from(self.reasoning_output_index.is_some())
                + usize::from(self.text_output_index.is_some())
                + self.tool_calls.len(),
        );
        if self.reasoning_output_index.is_some() {
            output_items.push(OutputItem::reasoning_done(
                &self.reasoning_id,
                &self.accumulated_reasoning,
            ));
        }
        if self.text_output_index.is_some() {
            output_items.push(OutputItem::message(
                &self.message_id,
                "completed",
                &text_content,
            ));
        }
        for tc in &self.tool_calls {
            output_items.push(OutputItem::function_call(
                &tc.call_id,
                &tc.name,
                &tc.arguments,
                "completed",
            ));
        }

        let (prompt_tokens, completion_tokens, total_tokens, cached_tokens) = match &self.usage {
            Some(u) => {
                let cached = u
                    .prompt_tokens_details
                    .as_ref()
                    .and_then(|d| d.cached_tokens)
                    .unwrap_or(0);
                (u.prompt_tokens, u.completion_tokens, u.total_tokens, cached)
            }
            None => (0, 0, 0, 0),
        };

        let completed_event = ResponseEvent {
            r#type: "response.completed",
            response: ResponseBody {
                id: &self.response_id,
                object: "response",
                status: "completed",
                model: &self.model,
                output: &output_items,
                usage: Some(ResponsesUsageBody {
                    input_tokens: prompt_tokens,
                    output_tokens: completion_tokens,
                    total_tokens,
                    prompt_tokens,
                    completion_tokens,
                    input_tokens_details: InputTokensDetails { cached_tokens },
                    output_tokens_details: OutputTokensDetails {
                        reasoning_tokens: 0,
                    },
                }),
            },
        };

        self.scratch.clear();
        append_sse_event(&mut self.scratch, "response.completed", &completed_event);
        self.scratch.extend_from_slice(b"data: [DONE]\n\n");
        self.flush_scratch();

        self.accumulated_reasoning.clear();
        self.accumulated_text.clear();
        self.tool_calls.clear();
        self.set_flag(FLAG_COMPLETED);
    }

    fn process_incoming_chunk(&mut self, chunk: Bytes) {
        if self.parser.push_bytes(chunk).is_err() {
            return;
        }

        while let Some(line_bytes) = self.parser.next_line() {
            let Ok(line) = std::str::from_utf8(&line_bytes) else {
                continue;
            };

            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }

            if trimmed.starts_with(':') {
                self.scratch.clear();
                self.scratch.extend_from_slice(trimmed.as_bytes());
                self.scratch.extend_from_slice(b"\n\n");
                self.flush_scratch();
                continue;
            }

            if trimmed.starts_with("event:") {
                continue;
            }

            let Some(payload) = parse_sse_data_line(trimmed) else {
                continue;
            };

            if payload == "[DONE]" {
                self.finish();
                continue;
            }

            self.process_payload(payload);
        }
    }

    fn handle_error_probe(&mut self, payload: &str, probe: ResponsesSseProbe<'_>) {
        if probe.r#type.as_deref() == Some("response.failed") {
            self.scratch.clear();
            self.scratch
                .extend_from_slice(b"event: response.failed\ndata: ");
            self.scratch.extend_from_slice(payload.as_bytes());
            self.scratch.extend_from_slice(b"\n\n");
            self.flush_scratch();
            self.set_flag(FLAG_COMPLETED);
            return;
        }
        let (code, msg) = match &probe.error {
            Some(serde_json::Value::Object(map)) => (
                map.get("code")
                    .and_then(|v| v.as_str())
                    .unwrap_or("internal_error"),
                map.get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("upstream error"),
            ),
            Some(serde_json::Value::String(s)) => ("internal_error", s.as_str()),
            _ => (
                probe
                    .code
                    .as_ref()
                    .and_then(|v| v.as_str())
                    .unwrap_or("internal_error"),
                probe.message.as_deref().unwrap_or("upstream error"),
            ),
        };
        let fail_event = ResponseEvent {
            r#type: "response.failed",
            response: ResponseFailedBody {
                id: &self.response_id,
                status: "failed",
                error: ResponseErrorBody { code, message: msg },
            },
        };
        emit_event_into(
            &mut self.scratch,
            &mut self.out_queue,
            "response.failed",
            &fail_event,
        );
        self.set_flag(FLAG_COMPLETED);
    }

    fn process_payload(&mut self, payload: &str) {
        let Ok(probe) = serde_json::from_str::<ResponsesSseProbe<'_>>(payload) else {
            return;
        };

        let may_be_error = payload.contains("\"error\"") || payload.contains("\"response.failed\"");
        if may_be_error
            && (probe.error.is_some()
                || probe.r#type.as_deref() == Some("error")
                || probe.r#type.as_deref() == Some("response.failed"))
        {
            self.handle_error_probe(payload, probe);
            return;
        }

        if let Some(id) = probe.id
            && self.response_id.starts_with("resp_req_")
        {
            self.response_id = format!("resp_{id}");
        }

        if let Some(u) = probe.usage {
            let incoming = u.to_openai_usage();
            self.usage = Some(match self.usage.take() {
                Some(prev) => crate::sse::merge_usage(prev, incoming),
                None => incoming,
            });
        }

        self.ensure_started();

        let Some(choices) = probe.choices else {
            return;
        };

        for c in choices {
            if let Some(delta) = c.delta {
                if let Some(reasoning) =
                    delta.reasoning_content.as_deref().filter(|s| !s.is_empty())
                {
                    let r_idx = match decode_output_index(self.reasoning_output_index) {
                        Some(idx) => idx,
                        None => {
                            let idx = self.next_output_index;
                            self.next_output_index = self.next_output_index.saturating_add(1);
                            self.reasoning_output_index = encode_output_index(idx);
                            emit_output_item_into(
                                &mut self.scratch,
                                &mut self.out_queue,
                                "response.output_item.added",
                                idx,
                                OutputItem::reasoning_added(&self.reasoning_id),
                            );
                            idx
                        }
                    };
                    self.emit_event(
                        "response.reasoning_text.delta",
                        &ReasoningDeltaEvent {
                            r#type: "response.reasoning_text.delta",
                            output_index: r_idx,
                            delta: reasoning,
                        },
                    );
                    if self
                        .accumulated_reasoning
                        .len()
                        .saturating_add(reasoning.len())
                        <= MAX_ACCUM_BYTES
                    {
                        self.accumulated_reasoning.push_str(reasoning);
                    }
                }

                if let Some(text) = delta.content.as_deref().filter(|s| !s.is_empty()) {
                    self.close_reasoning();
                    let t_idx = match decode_output_index(self.text_output_index) {
                        Some(idx) => idx,
                        None => {
                            let idx = self.next_output_index;
                            self.next_output_index = self.next_output_index.saturating_add(1);
                            self.text_output_index = encode_output_index(idx);
                            emit_output_item_into(
                                &mut self.scratch,
                                &mut self.out_queue,
                                "response.output_item.added",
                                idx,
                                OutputItem::message(&self.message_id, "in_progress", &[]),
                            );
                            idx
                        }
                    };
                    self.emit_event(
                        "response.output_text.delta",
                        &TextDeltaEvent {
                            r#type: "response.output_text.delta",
                            output_index: t_idx,
                            content_index: 0,
                            delta: text,
                        },
                    );
                    if self.accumulated_text.len().saturating_add(text.len()) <= MAX_ACCUM_BYTES {
                        self.accumulated_text.push_str(text);
                    }
                }

                if let Some(tool_calls) = delta.tool_calls {
                    self.close_reasoning();
                    self.close_text();

                    for tc in tool_calls {
                        let tc_idx = tc.index.unwrap_or(0);
                        let mut fallback_call_id: Option<String> = None;
                        let (pos, out_idx) = match self
                            .tool_calls
                            .iter()
                            .position(|t| t.tool_index == tc_idx)
                        {
                            Some(p) => (Some(p), self.tool_calls[p].output_index as u32),
                            None => {
                                let out_idx = self.next_output_index;
                                self.next_output_index = self.next_output_index.saturating_add(1);
                                let raw_id = tc.id.as_deref().unwrap_or("");
                                let call_id = if raw_id.is_empty() {
                                    format!("call_{out_idx}")
                                } else {
                                    raw_id.to_string()
                                };
                                let name = tc
                                    .function
                                    .as_ref()
                                    .and_then(|f| f.name.as_deref())
                                    .unwrap_or("")
                                    .to_string();

                                emit_output_item_into(
                                    &mut self.scratch,
                                    &mut self.out_queue,
                                    "response.output_item.added",
                                    out_idx,
                                    OutputItem::function_call(&call_id, &name, "", "in_progress"),
                                );

                                if self.tool_calls.len() < 128 {
                                    let idx = self.tool_calls.len();
                                    self.tool_calls.push(StreamToolCall {
                                        tool_index: tc_idx,
                                        output_index: out_idx as usize,
                                        call_id,
                                        name,
                                        arguments: String::new(),
                                        done_emitted: false,
                                    });
                                    (Some(idx), out_idx)
                                } else {
                                    fallback_call_id = Some(call_id);
                                    (None, out_idx)
                                }
                            }
                        };

                        if let Some(func) = tc.function
                            && let Some(args) = func.arguments.as_deref().filter(|s| !s.is_empty())
                        {
                            let call_id: &str = if let Some(p) = pos {
                                let t = &mut self.tool_calls[p];
                                if t.arguments.len().saturating_add(args.len())
                                    <= MAX_TOOL_ARGS_BYTES
                                {
                                    t.arguments.push_str(args);
                                }
                                &t.call_id
                            } else {
                                fallback_call_id.as_deref().unwrap_or("")
                            };
                            emit_event_into(
                                &mut self.scratch,
                                &mut self.out_queue,
                                "response.function_call_arguments.delta",
                                &ToolArgsDeltaEvent {
                                    r#type: "response.function_call_arguments.delta",
                                    output_index: out_idx,
                                    call_id,
                                    delta: args,
                                },
                            );
                        }
                    }
                }
            }

            if c.finish_reason.is_some() {
                self.close_reasoning();
                self.close_text();
                self.close_tool_calls();
            }
        }
    }
}

impl<S: Stream<Item = Bytes> + Unpin> Stream for OpenAIToResponsesSseStream<S> {
    type Item = std::result::Result<Bytes, std::convert::Infallible>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();

        loop {
            if let Some(chunk) = this.out_queue.pop_front() {
                return Poll::Ready(Some(Ok(chunk)));
            }

            match Pin::new(&mut this.inner).poll_next(cx) {
                Poll::Ready(Some(chunk)) => this.process_incoming_chunk(chunk),
                Poll::Ready(None) => {
                    if !this.has_flag(FLAG_COMPLETED) {
                        if !this.parser.remaining_bytes().is_empty() {
                            this.process_incoming_chunk(Bytes::from_static(b"\n"));
                        }
                        if !this.has_flag(FLAG_COMPLETED) {
                            this.finish();
                        }
                        if let Some(chunk) = this.out_queue.pop_front() {
                            return Poll::Ready(Some(Ok(chunk)));
                        }
                    }
                    return Poll::Ready(None);
                }
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}
