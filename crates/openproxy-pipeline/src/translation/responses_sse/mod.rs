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

#[cfg(test)]
#[path = "../../../tests/unit/translation__responses_sse__tests.rs"]
mod tests;

use crate::sse::{MAX_SSE_LINE_BYTES, SseParser, append_sse_event, parse_sse_data_line};
use bytes::{Bytes, BytesMut};
use futures_util::stream::Stream;
use openproxy_types::OpenAIUsage;
use serde::Serialize;
use serde_json::json;
use std::collections::VecDeque;
use std::pin::Pin;
use std::task::{Context, Poll};

const MAX_SCRATCH_CAP: usize = 16_384;

#[derive(Serialize)]
struct ReasoningDeltaEvent<'a> {
    r#type: &'static str,
    output_index: usize,
    delta: &'a str,
}

#[derive(Serialize)]
struct TextDeltaEvent<'a> {
    r#type: &'static str,
    output_index: usize,
    content_index: u32,
    delta: &'a str,
}

#[derive(Serialize)]
struct ToolArgsDeltaEvent<'a> {
    r#type: &'static str,
    output_index: usize,
    call_id: &'a str,
    delta: &'a str,
}

pub struct OpenAIToResponsesSseStream<S> {
    inner: S,
    response_id: String,
    model: String,
    has_started: bool,
    has_completed: bool,
    reasoning_output_index: Option<usize>,
    reasoning_done: bool,
    accumulated_reasoning: String,
    reasoning_id: String,
    text_output_index: Option<usize>,
    text_done: bool,
    accumulated_text: String,
    message_id: String,
    tool_calls: Vec<StreamToolCall>,
    next_output_index: usize,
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
            has_started: false,
            has_completed: false,
            reasoning_output_index: None,
            reasoning_done: false,
            accumulated_reasoning: String::new(),
            reasoning_id,
            text_output_index: None,
            text_done: false,
            accumulated_text: String::new(),
            message_id,
            tool_calls: Vec::new(),
            next_output_index: 0,
            usage: None,
            parser: SseParser::new(MAX_SSE_LINE_BYTES),
            scratch: BytesMut::new(),
            out_queue: VecDeque::new(),
        }
    }

    fn emit_event<T: Serialize + ?Sized>(&mut self, event_name: &str, payload: &T) {
        self.scratch.clear();
        append_sse_event(&mut self.scratch, event_name, payload);
        self.out_queue.push_back(self.scratch.split().freeze());
        if self.scratch.capacity() > MAX_SCRATCH_CAP {
            self.scratch = BytesMut::new();
        }
    }

    fn ensure_started(&mut self) {
        if self.has_started {
            return;
        }
        self.has_started = true;
        let start_event = json!({
            "type": "response.created",
            "response": {
                "id": self.response_id,
                "object": "response",
                "status": "in_progress",
                "model": self.model,
                "output": []
            }
        });
        self.emit_event("response.created", &start_event);
    }

    fn close_reasoning(&mut self) {
        if let Some(r_idx) = self.reasoning_output_index
            && !self.reasoning_done
        {
            let done_event = json!({
                "type": "response.output_item.done",
                "output_index": r_idx,
                "item": {
                    "id": self.reasoning_id,
                    "type": "reasoning",
                    "summary": [],
                    "content": [{
                        "type": "reasoning_text",
                        "text": self.accumulated_reasoning,
                    }]
                }
            });
            self.emit_event("response.output_item.done", &done_event);
            self.reasoning_done = true;
        }
    }

    fn close_text(&mut self) {
        if let Some(t_idx) = self.text_output_index
            && !self.text_done
        {
            let done_event = json!({
                "type": "response.output_item.done",
                "output_index": t_idx,
                "item": {
                    "id": self.message_id,
                    "type": "message",
                    "status": "completed",
                    "role": "assistant",
                    "content": [{
                        "type": "output_text",
                        "text": self.accumulated_text,
                    }]
                }
            });
            self.emit_event("response.output_item.done", &done_event);
            self.text_done = true;
        }
    }

    fn close_tool_calls(&mut self) {
        for tc in &mut self.tool_calls {
            if !tc.done_emitted {
                let mut b = BytesMut::with_capacity(256);
                let args_done = json!({
                    "type": "response.function_call_arguments.done",
                    "output_index": tc.output_index,
                    "call_id": tc.call_id,
                    "arguments": tc.arguments,
                });
                append_sse_event(&mut b, "response.function_call_arguments.done", &args_done);

                let item_done = json!({
                    "type": "response.output_item.done",
                    "output_index": tc.output_index,
                    "item": {
                        "id": tc.call_id,
                        "type": "function_call",
                        "status": "completed",
                        "call_id": tc.call_id,
                        "name": tc.name,
                        "arguments": tc.arguments,
                    }
                });
                append_sse_event(&mut b, "response.output_item.done", &item_done);
                self.out_queue.push_back(b.freeze());
                tc.done_emitted = true;
            }
        }
    }

    fn finish(&mut self) {
        if self.has_completed {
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
            let mut b = BytesMut::with_capacity(256);
            let add_event = json!({
                "type": "response.output_item.added",
                "output_index": 0,
                "item": {
                    "id": self.message_id,
                    "type": "message",
                    "status": "in_progress",
                    "role": "assistant",
                    "content": []
                }
            });
            append_sse_event(&mut b, "response.output_item.added", &add_event);

            let done_event = json!({
                "type": "response.output_item.done",
                "output_index": 0,
                "item": {
                    "id": self.message_id,
                    "type": "message",
                    "status": "completed",
                    "role": "assistant",
                    "content": [{
                        "type": "output_text",
                        "text": ""
                    }]
                }
            });
            append_sse_event(&mut b, "response.output_item.done", &done_event);
            self.out_queue.push_back(b.freeze());
            self.text_output_index = Some(0);
            self.text_done = true;
        }

        let mut output_items = Vec::new();
        if self.reasoning_output_index.is_some() {
            let reasoning_text = std::mem::take(&mut self.accumulated_reasoning);
            output_items.push(json!({
                "id": self.reasoning_id,
                "type": "reasoning",
                "summary": [],
                "content": [{
                    "type": "reasoning_text",
                    "text": reasoning_text,
                }]
            }));
        }
        if self.text_output_index.is_some() {
            let final_text = std::mem::take(&mut self.accumulated_text);
            output_items.push(json!({
                "id": self.message_id,
                "type": "message",
                "status": "completed",
                "role": "assistant",
                "content": [{
                    "type": "output_text",
                    "text": final_text,
                }]
            }));
        }
        for tc in std::mem::take(&mut self.tool_calls) {
            output_items.push(json!({
                "id": tc.call_id,
                "type": "function_call",
                "status": "completed",
                "call_id": tc.call_id,
                "name": tc.name,
                "arguments": tc.arguments,
            }));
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

        let usage_val = json!({
            "input_tokens": prompt_tokens,
            "output_tokens": completion_tokens,
            "total_tokens": total_tokens,
            "prompt_tokens": prompt_tokens,
            "completion_tokens": completion_tokens,
            "input_tokens_details": {
                "cached_tokens": cached_tokens,
            },
            "output_tokens_details": {
                "reasoning_tokens": 0,
            }
        });

        let completed_event = json!({
            "type": "response.completed",
            "response": {
                "id": self.response_id,
                "object": "response",
                "status": "completed",
                "model": self.model,
                "output": output_items,
                "usage": usage_val,
            }
        });

        let mut b = BytesMut::with_capacity(512);
        append_sse_event(&mut b, "response.completed", &completed_event);
        b.extend_from_slice(b"data: [DONE]\n\n");
        self.out_queue.push_back(b.freeze());
        self.has_completed = true;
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
                let mut b = BytesMut::with_capacity(trimmed.len() + 2);
                b.extend_from_slice(trimmed.as_bytes());
                b.extend_from_slice(b"\n\n");
                self.out_queue.push_back(b.freeze());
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
            let mut b = BytesMut::with_capacity(payload.len() + 32);
            b.extend_from_slice(b"event: response.failed\ndata: ");
            b.extend_from_slice(payload.as_bytes());
            b.extend_from_slice(b"\n\n");
            self.out_queue.push_back(b.freeze());
            self.has_completed = true;
            return;
        }
        let (code, msg) = match probe.error {
            Some(serde_json::Value::Object(map)) => {
                let c = map
                    .get("code")
                    .and_then(|v| v.as_str())
                    .unwrap_or("internal_error")
                    .to_string();
                let m = map
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("upstream error")
                    .to_string();
                (c, m)
            }
            Some(serde_json::Value::String(s)) => ("internal_error".to_string(), s),
            _ => {
                let c = probe
                    .code
                    .as_ref()
                    .and_then(|v| v.as_str())
                    .unwrap_or("internal_error")
                    .to_string();
                let m = probe
                    .message
                    .as_deref()
                    .unwrap_or("upstream error")
                    .to_string();
                (c, m)
            }
        };
        let fail_event = json!({
            "type": "response.failed",
            "response": {
                "id": self.response_id,
                "status": "failed",
                "error": {
                    "code": code,
                    "message": msg,
                }
            }
        });
        self.emit_event("response.failed", &fail_event);
        self.has_completed = true;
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
                    let r_idx = match self.reasoning_output_index {
                        Some(idx) => idx,
                        None => {
                            let idx = self.next_output_index;
                            self.next_output_index += 1;
                            self.reasoning_output_index = Some(idx);
                            let add_event = json!({
                                "type": "response.output_item.added",
                                "output_index": idx,
                                "item": {
                                    "id": self.reasoning_id,
                                    "type": "reasoning",
                                }
                            });
                            self.emit_event("response.output_item.added", &add_event);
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
                        <= 4 * 1024 * 1024
                    {
                        self.accumulated_reasoning.push_str(reasoning);
                    }
                }

                if let Some(text) = delta.content.as_deref().filter(|s| !s.is_empty()) {
                    self.close_reasoning();
                    let t_idx = match self.text_output_index {
                        Some(idx) => idx,
                        None => {
                            let idx = self.next_output_index;
                            self.next_output_index += 1;
                            self.text_output_index = Some(idx);
                            let add_event = json!({
                                "type": "response.output_item.added",
                                "output_index": idx,
                                "item": {
                                    "id": self.message_id,
                                    "type": "message",
                                    "status": "in_progress",
                                    "role": "assistant",
                                    "content": []
                                }
                            });
                            self.emit_event("response.output_item.added", &add_event);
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
                    if self.accumulated_text.len().saturating_add(text.len()) <= 4 * 1024 * 1024 {
                        self.accumulated_text.push_str(text);
                    }
                }

                if let Some(tool_calls) = delta.tool_calls {
                    self.close_reasoning();
                    self.close_text();

                    for tc in tool_calls {
                        let tc_idx = tc.index.unwrap_or(0);
                        let pos = self.tool_calls.iter().position(|t| t.tool_index == tc_idx);
                        let (out_idx, call_id) = match pos {
                            Some(p) => (
                                self.tool_calls[p].output_index,
                                self.tool_calls[p].call_id.clone(),
                            ),
                            None => {
                                let out_idx = self.next_output_index;
                                self.next_output_index += 1;
                                let id = tc.id.as_deref().unwrap_or("").to_string();
                                let call_id = if id.is_empty() {
                                    format!("call_{out_idx}")
                                } else {
                                    id
                                };
                                let name = tc
                                    .function
                                    .as_ref()
                                    .and_then(|f| f.name.as_deref())
                                    .unwrap_or("")
                                    .to_string();

                                let add_event = json!({
                                    "type": "response.output_item.added",
                                    "output_index": out_idx,
                                    "item": {
                                        "id": call_id,
                                        "type": "function_call",
                                        "status": "in_progress",
                                        "call_id": call_id,
                                        "name": name,
                                        "arguments": ""
                                    }
                                });
                                self.emit_event("response.output_item.added", &add_event);

                                if self.tool_calls.len() < 128 {
                                    self.tool_calls.push(StreamToolCall {
                                        tool_index: tc_idx,
                                        output_index: out_idx,
                                        call_id: call_id.clone(),
                                        name,
                                        arguments: String::new(),
                                        done_emitted: false,
                                    });
                                }
                                (out_idx, call_id)
                            }
                        };

                        if let Some(func) = tc.function
                            && let Some(args) = func.arguments.as_deref().filter(|s| !s.is_empty())
                        {
                            if let Some(t) =
                                self.tool_calls.iter_mut().find(|t| t.tool_index == tc_idx)
                                && t.arguments.len().saturating_add(args.len()) <= 1024 * 1024
                            {
                                t.arguments.push_str(args);
                            }
                            self.emit_event(
                                "response.function_call_arguments.delta",
                                &ToolArgsDeltaEvent {
                                    r#type: "response.function_call_arguments.delta",
                                    output_index: out_idx,
                                    call_id: &call_id,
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
                Poll::Ready(Some(chunk)) => {
                    this.process_incoming_chunk(chunk);
                }
                Poll::Ready(None) => {
                    if !this.has_completed {
                        if !this.parser.remaining_bytes().is_empty() {
                            this.process_incoming_chunk(Bytes::from_static(b"\n"));
                        }
                        if !this.has_completed {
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
