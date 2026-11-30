use super::hermes_json::HermesJsonParser;
use super::minimax_xml::MiniMaxXmlParser;
use super::parser::InlineToolParser;
use super::types::ParsedToolCall;
use crate::streaming::{StreamAction, StreamingChunkStage};
use serde_json::Value;

const TOOL_TAG_CANDIDATES: &[(&str, &str)] = &[
    ("<tool_call", "</tool_call>"),
    ("<tool_calls", "</tool_calls>"),
    ("<function_calls", "</function_calls>"),
    ("<tools", "</tools>"),
    ("<tool", "</tool>"),
    ("<｜｜DSML｜｜ calls>", "</｜｜DSML｜｜ calls>"),
    ("<｜｜DSML｜｜ calls", "</｜｜DSML｜｜ calls>"),
    ("<｜DSML｜ calls>", "</｜DSML｜ calls>"),
    ("<｜DSML｜ calls", "</｜DSML｜ calls>"),
    ("<｜｜DSML｜｜ invoke", "</｜｜DSML｜｜ invoke>"),
    ("<｜DSML｜ invoke", "</｜DSML｜ invoke>"),
    ("<invoke", "</invoke>"),
    ("<function_call", "</function_call>"),
    ("<function", "</function>"),
    ("<call", "</call>"),
    ("<action", "</action>"),
];

const MAX_TOOL_BUFFER_BYTES: usize = 262_144; // 256 KiB safety cap

/// Intercepts inline `<tool_call>` blocks arriving in `content` deltas and
/// converts them into structured `tool_calls` SSE chunks.
#[derive(Debug, Default, Clone)]
pub struct InlineToolStreamExtractor {
    pub inside_tool_call: bool,
    pub expected_close_tag: Option<String>,
    pub tool_buffer: String,
    pub partial_tag_buffer: String,
    pub emitted_tool_call: bool,
    pub tool_call_index: u32,
}

impl InlineToolStreamExtractor {
    pub fn new() -> Self {
        Self::default()
    }

    fn build_tool_calls_value(&mut self, calls: Vec<ParsedToolCall>) -> Vec<Value> {
        let tc_array: Vec<Value> = calls
            .into_iter()
            .enumerate()
            .map(|(i, tc)| {
                serde_json::json!({
                    "index": self.tool_call_index + i as u32,
                    "id": tc.id,
                    "type": "function",
                    "function": {
                        "name": tc.name,
                        "arguments": tc.arguments,
                    }
                })
            })
            .collect();
        self.tool_call_index += tc_array.len() as u32;
        tc_array
    }
}

impl StreamingChunkStage for InlineToolStreamExtractor {
    fn process_chunk(&mut self, payload: &str) -> StreamAction {
        if !self.inside_tool_call
            && self.tool_buffer.is_empty()
            && self.partial_tag_buffer.is_empty()
            && !payload.contains("\\u")
            && !payload.contains("\\U")
            && !may_contain_inline_tool_or_partial(payload)
        {
            if self.emitted_tool_call {
                const TARGETS: [(&str, &str); 4] = [
                    (
                        "\"finish_reason\":\"stop\"",
                        "\"finish_reason\":\"tool_calls\"",
                    ),
                    (
                        "\"finish_reason\": \"stop\"",
                        "\"finish_reason\": \"tool_calls\"",
                    ),
                    (
                        "\"finish_reason\":\"end_turn\"",
                        "\"finish_reason\":\"tool_calls\"",
                    ),
                    (
                        "\"finish_reason\": \"end_turn\"",
                        "\"finish_reason\": \"tool_calls\"",
                    ),
                ];
                for &(from, to) in &TARGETS {
                    if let Some(pos) = payload.find(from) {
                        let mut res = String::with_capacity(payload.len() + to.len() - from.len());
                        res.push_str(&payload[..pos]);
                        res.push_str(to);
                        res.push_str(&payload[pos + from.len()..]);
                        return StreamAction::Mutate(res);
                    }
                }
            }
            return StreamAction::Passthrough;
        }

        let Ok(mut chunk_val) = serde_json::from_str::<Value>(payload) else {
            return StreamAction::Passthrough;
        };

        let is_stop = chunk_val
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(|c| c.get("finish_reason"))
            .and_then(Value::as_str)
            .is_some_and(|fr| fr == "stop" || fr == "end_turn");

        let has_content_delta = chunk_val
            .pointer("/choices/0/delta/content")
            .and_then(Value::as_str)
            .is_some();

        if is_stop
            && self.emitted_tool_call
            && !has_content_delta
            && let Some(choice) = chunk_val.pointer_mut("/choices/0")
        {
            choice["finish_reason"] = Value::String("tool_calls".to_string());
            if let Ok(mutated) = serde_json::to_string(&chunk_val) {
                return StreamAction::Mutate(mutated);
            }
        }

        let Some(choice) = chunk_val
            .get_mut("choices")
            .and_then(Value::as_array_mut)
            .and_then(|arr| arr.first_mut())
        else {
            return StreamAction::Passthrough;
        };

        let Some(delta) = choice.get_mut("delta") else {
            return StreamAction::Passthrough;
        };

        let Some(content_val) = delta.get("content").and_then(Value::as_str) else {
            return StreamAction::Passthrough;
        };

        let raw_chunk_content = content_val.to_string();
        let full_content = if !self.partial_tag_buffer.is_empty() {
            let mut s = std::mem::take(&mut self.partial_tag_buffer);
            s.push_str(&raw_chunk_content);
            s
        } else {
            raw_chunk_content
        };

        let mut chunk_tool_calls = Vec::new();
        let mut clean_text = String::new();
        let mut text_to_process = String::new();

        if self.inside_tool_call {
            self.tool_buffer.push_str(&full_content);
            if self.tool_buffer.len() > MAX_TOOL_BUFFER_BYTES {
                clean_text.push_str(&std::mem::take(&mut self.tool_buffer));
                self.inside_tool_call = false;
                self.expected_close_tag = None;
            } else {
                let close_tag = self
                    .expected_close_tag
                    .clone()
                    .unwrap_or_else(|| "</tool_call>".to_string());

                if let Some(close_pos) = find_close_tag_in_buffer(&self.tool_buffer, &close_tag) {
                    let tool_block = self.tool_buffer[..close_pos].to_string();
                    let remainder = self.tool_buffer[close_pos..].to_string();
                    self.tool_buffer.clear();
                    self.inside_tool_call = false;
                    self.expected_close_tag = None;

                    if let Some(calls) = parse_tool_block(&tool_block) {
                        self.emitted_tool_call = true;
                        chunk_tool_calls.extend(calls);
                    } else {
                        clean_text.push_str(&tool_block);
                    }
                    text_to_process = remainder;
                } else {
                    return StreamAction::Skip;
                }
            }
        } else {
            text_to_process = full_content;
        }

        let mut cursor = 0;
        while cursor < text_to_process.len() {
            let slice = &text_to_process[cursor..];
            if let Some((open_start, open_end, close_tag)) = find_earliest_tool_tag(slice) {
                if open_start > 0 {
                    append_clean_text(&mut clean_text, &slice[..open_start]);
                }
                let open_tag_slice = &slice[open_start..open_end];
                let is_self_closing = open_tag_slice[..open_tag_slice.len().saturating_sub(1)]
                    .trim_end()
                    .ends_with('/');

                if is_self_closing {
                    let tool_block = open_tag_slice;
                    if let Some(calls) = parse_tool_block(tool_block) {
                        self.emitted_tool_call = true;
                        chunk_tool_calls.extend(calls);
                    } else {
                        append_clean_text(&mut clean_text, tool_block);
                    }
                    cursor += open_end;
                } else {
                    let after_open = &slice[open_end..];
                    if let Some(close_pos) = find_close_tag_in_buffer(after_open, close_tag) {
                        let full_tool_end = open_end + close_pos;
                        let tool_block = &slice[open_start..full_tool_end];
                        if let Some(calls) = parse_tool_block(tool_block) {
                            self.emitted_tool_call = true;
                            chunk_tool_calls.extend(calls);
                        } else {
                            append_clean_text(&mut clean_text, tool_block);
                        }
                        cursor += full_tool_end;
                    } else {
                        self.inside_tool_call = true;
                        self.expected_close_tag = Some(close_tag.to_string());
                        self.tool_buffer.push_str(&slice[open_start..]);
                        break;
                    }
                }
            } else {
                let (safe, partial) = extract_trailing_partial_tag_prefix(slice);
                if !safe.is_empty() {
                    append_clean_text(&mut clean_text, safe);
                }
                if !partial.is_empty() {
                    self.partial_tag_buffer = partial.to_string();
                }
                break;
            }
        }

        if !chunk_tool_calls.is_empty() {
            let tc_array = self.build_tool_calls_value(chunk_tool_calls);
            let trimmed_clean = clean_text.trim();
            if let Some(obj) = delta.as_object_mut() {
                if trimmed_clean.is_empty() {
                    obj.remove("content");
                } else {
                    obj.insert(
                        "content".to_string(),
                        Value::String(trimmed_clean.to_string()),
                    );
                }
                obj.insert("tool_calls".to_string(), Value::Array(tc_array));
            }
            if choice.get("finish_reason").is_some_and(|v| !v.is_null()) {
                choice["finish_reason"] = Value::String("tool_calls".to_string());
            }
            if let Ok(mutated) = serde_json::to_string(&chunk_val) {
                return StreamAction::Mutate(mutated);
            }
        } else if self.inside_tool_call || !self.partial_tag_buffer.is_empty() {
            if clean_text.is_empty() {
                return StreamAction::Skip;
            }
            delta["content"] = Value::String(clean_text);
            if let Ok(mutated) = serde_json::to_string(&chunk_val) {
                return StreamAction::Mutate(mutated);
            }
        } else if is_stop && self.emitted_tool_call {
            choice["finish_reason"] = Value::String("tool_calls".to_string());
            if let Ok(mutated) = serde_json::to_string(&chunk_val) {
                return StreamAction::Mutate(mutated);
            }
        } else if clean_text != content_val {
            delta["content"] = Value::String(clean_text);
            if let Ok(mutated) = serde_json::to_string(&chunk_val) {
                return StreamAction::Mutate(mutated);
            }
        }

        StreamAction::Passthrough
    }

    fn finalize(&mut self) -> Option<String> {
        let mut residual = std::mem::take(&mut self.partial_tag_buffer);
        residual.push_str(&self.tool_buffer);
        self.tool_buffer.clear();
        self.inside_tool_call = false;
        self.expected_close_tag = None;

        if residual.trim().is_empty() {
            return None;
        }

        if let Some(calls) = parse_tool_block(&residual) {
            self.emitted_tool_call = true;
            let tc_array = self.build_tool_calls_value(calls);
            let chunk = serde_json::json!({
                "choices": [{
                    "index": 0,
                    "delta": {
                        "tool_calls": tc_array
                    },
                    "finish_reason": "tool_calls"
                }]
            });
            return serde_json::to_string(&chunk).ok();
        }

        let chunk = serde_json::json!({
            "choices": [{
                "index": 0,
                "delta": {
                    "content": residual
                },
                "finish_reason": null
            }]
        });
        serde_json::to_string(&chunk).ok()
    }
}

fn parse_tool_block(block: &str) -> Option<Vec<ParsedToolCall>> {
    let trimmed = block.trim();
    if trimmed.is_empty() {
        return None;
    }
    let xml_parser = MiniMaxXmlParser::new();
    if let Some(calls) = xml_parser.parse_block(trimmed) {
        return Some(calls);
    }
    let inner = strip_tool_call_tags(trimmed);
    let json_parser = HermesJsonParser::new();
    if let Some(calls) = json_parser.parse_block(inner) {
        return Some(calls);
    }
    None
}

fn find_earliest_tool_tag(input: &str) -> Option<(usize, usize, &'static str)> {
    let mut earliest = find_ignore_ascii_case(input, "[TOOL_CALLS]")
        .map(|pos| (pos, pos + "[TOOL_CALLS]".len(), "]"));
    if let Some(tag) = super::minimax_xml::find_earliest_open_close_tag(input, TOOL_TAG_CANDIDATES)
        && earliest.is_none_or(|(p, _, _)| tag.0 < p)
    {
        earliest = Some(tag);
    }
    earliest
}

fn find_balanced_json_end(buffer: &str) -> Option<usize> {
    const MARKER: &str = "[TOOL_CALLS]";
    let search_start = if find_ignore_ascii_case(buffer, MARKER) == Some(0) {
        MARKER.len()
    } else {
        0
    };
    let bytes = buffer.as_bytes();
    let mut i = search_start;
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i >= bytes.len() || !matches!(bytes[i], b'[' | b'{') {
        return None;
    }

    let mut depth: usize = 0;
    let mut in_string = false;
    let mut escaped = false;

    while i < bytes.len() {
        let b = bytes[i];
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
        } else {
            match b {
                b'"' => in_string = true,
                b'[' | b'{' => depth += 1,
                b']' | b'}' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return Some(i + 1);
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    None
}

fn find_close_tag_in_buffer(buffer: &str, expected_close: &str) -> Option<usize> {
    if expected_close == "]" || expected_close == "}" {
        return find_balanced_json_end(buffer);
    }
    if let Some(pos) = find_ignore_ascii_case(buffer, expected_close) {
        return Some(pos + expected_close.len());
    }
    // Also tolerate alternative spacing for DSML closing tags:
    // e.g. "</｜｜DSML｜｜ calls>" vs "</｜DSML｜ calls>" vs "</calls>"
    if expected_close.contains("calls>") {
        for alt in &["</｜｜DSML｜｜ calls>", "</｜DSML｜ calls>", "</calls>"] {
            if let Some(pos) = find_ignore_ascii_case(buffer, alt) {
                return Some(pos + alt.len());
            }
        }
    }
    if expected_close.contains("invoke>") {
        for alt in &["</｜｜DSML｜｜ invoke>", "</｜DSML｜ invoke>", "</invoke>"] {
            if let Some(pos) = find_ignore_ascii_case(buffer, alt) {
                return Some(pos + alt.len());
            }
        }
    }
    None
}

#[inline]
fn may_contain_inline_tool_or_partial(payload: &str) -> bool {
    let bytes = payload.as_bytes();
    for idx in memchr::memchr_iter(b'<', bytes) {
        let tail = &bytes[idx + 1..];
        if tail.is_empty() || tail[0] == b'"' || tail[0] == 0xEF {
            return true;
        }
        let b0 = tail[0].to_ascii_lowercase();
        if matches!(b0, b't' | b'f' | b'i' | b'c' | b'a') {
            if tail.len() == 1 || tail[1] == b'"' {
                return true;
            }
            let b1 = tail[1].to_ascii_lowercase();
            if matches!(
                (b0, b1),
                (b't', b'o') | (b'f', b'u') | (b'i', b'n') | (b'c', b'a') | (b'a', b'c')
            ) {
                return true;
            }
        }
    }
    for idx in memchr::memchr_iter(b'[', bytes) {
        let tail = &bytes[idx + 1..];
        if tail.is_empty() || tail[0] == b'"' || tail[0].eq_ignore_ascii_case(&b't') {
            return true;
        }
    }
    false
}

fn extract_trailing_partial_tag_prefix(s: &str) -> (&str, &str) {
    if s.is_empty() {
        return (s, "");
    }
    let last_lt = s.rfind('<');
    let last_bracket = s.rfind('[');
    let candidate_start = match (last_lt, last_bracket) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (Some(a), None) => Some(a),
        (None, Some(b)) => Some(b),
        (None, None) => None,
    };

    if let Some(start) = candidate_start {
        let suffix = &s[start..];
        if !suffix.contains('>') && !suffix.contains(']') && suffix.len() <= 1024 {
            let suffix_bytes = suffix.as_bytes();
            let matches_prefix = TOOL_TAG_CANDIDATES.iter().any(|(open, _)| {
                let open_bytes = open.as_bytes();
                if open_bytes.len() >= suffix_bytes.len()
                    && open_bytes[..suffix_bytes.len()].eq_ignore_ascii_case(suffix_bytes)
                {
                    return true;
                }
                if suffix_bytes.len() >= open_bytes.len()
                    && suffix_bytes[..open_bytes.len()].eq_ignore_ascii_case(open_bytes)
                {
                    let next_b = suffix_bytes.get(open_bytes.len());
                    return next_b
                        .is_none_or(|&b| b.is_ascii_whitespace() || b == b'/' || b == b'>');
                }
                false
            }) || {
                const MARKER: &[u8] = b"[tool_calls]";
                (MARKER.len() >= suffix_bytes.len()
                    && MARKER[..suffix_bytes.len()].eq_ignore_ascii_case(suffix_bytes))
                    || (suffix_bytes.len() >= MARKER.len()
                        && suffix_bytes[..MARKER.len()].eq_ignore_ascii_case(MARKER))
            };
            if matches_prefix {
                return (&s[..start], suffix);
            }
        }
    }
    (s, "")
}

fn append_clean_text(clean: &mut String, part: &str) {
    if clean.ends_with(char::is_whitespace) && part.starts_with(char::is_whitespace) {
        clean.push_str(part.trim_start());
    } else {
        clean.push_str(part);
    }
}

fn strip_tool_call_tags(s: &str) -> &str {
    let mut trimmed = s.trim();
    if let Some(pos) = find_ignore_ascii_case(trimmed, "[TOOL_CALLS]")
        && pos == 0
    {
        trimmed = trimmed["[TOOL_CALLS]".len()..].trim();
    }
    for &(open, _) in TOOL_TAG_CANDIDATES {
        if let Some(pos) = find_ignore_ascii_case(trimmed, open)
            && pos == 0
            && let Some(gt_pos) = trimmed.find('>')
        {
            trimmed = trimmed[gt_pos + 1..].trim();
            break;
        }
    }
    for &(_, close) in TOOL_TAG_CANDIDATES {
        if let Some(pos) = find_ignore_ascii_case(trimmed, close) {
            trimmed = trimmed[..pos].trim();
            break;
        }
    }
    trimmed
}

use crate::think_extractor::find_ignore_ascii_case;

#[cfg(test)]
mod stream_bracket_tests {
    use super::*;
    use crate::streaming::{StreamAction, StreamingChunkStage};

    fn make_chunk(content: &str) -> String {
        serde_json::json!({
            "choices": [{
                "index": 0,
                "delta": { "content": content },
                "finish_reason": null
            }]
        })
        .to_string()
    }

    #[test]
    fn tool_calls_bracket_marker_split_across_arbitrary_chunks() {
        let full = r#"[TOOL_CALLS][{"name":"calc","arguments":{"nested":{"x":1}}}]"#;
        for chunk_size in [1, 2, 3, 5, 7, 11, 13, 19] {
            let mut extractor = InlineToolStreamExtractor::new();
            let mut emitted_calls = Vec::new();
            let mut offset = 0;
            while offset < full.len() {
                let end = (offset + chunk_size).min(full.len());
                let chunk = make_chunk(&full[offset..end]);
                offset = end;
                if let StreamAction::Mutate(m) = extractor.process_chunk(&chunk) {
                    let v: Value = serde_json::from_str(&m).unwrap();
                    if let Some(tcs) = v
                        .pointer("/choices/0/delta/tool_calls")
                        .and_then(Value::as_array)
                    {
                        emitted_calls.extend(tcs.clone());
                    }
                }
            }
            if let Some(res) = extractor.finalize() {
                let v: Value = serde_json::from_str(&res).unwrap();
                if let Some(tcs) = v
                    .pointer("/choices/0/delta/tool_calls")
                    .and_then(Value::as_array)
                {
                    emitted_calls.extend(tcs.clone());
                }
            }
            assert_eq!(emitted_calls.len(), 1, "chunk_size={chunk_size}");
            assert_eq!(emitted_calls[0]["function"]["name"], "calc");
            let args: Value =
                serde_json::from_str(emitted_calls[0]["function"]["arguments"].as_str().unwrap())
                    .unwrap();
            assert_eq!(args, serde_json::json!({"nested": {"x": 1}}));
        }
    }

    #[test]
    fn tool_calls_bracket_marker_ignores_escaped_quotes_and_brackets_in_strings() {
        let parts = [
            r#"[TOOL_CALLS][{"name":"echo","arguments":"#,
            r#"{"text":"a]b}c\"}"#,
            r#""}}]"#,
        ];
        let mut extractor = InlineToolStreamExtractor::new();
        let mut emitted = None;
        for part in parts {
            if let StreamAction::Mutate(m) = extractor.process_chunk(&make_chunk(part)) {
                emitted = Some(m);
            }
        }
        let v: Value = serde_json::from_str(&emitted.expect("tool call emitted")).unwrap();
        let tcs = v
            .pointer("/choices/0/delta/tool_calls")
            .unwrap()
            .as_array()
            .unwrap();
        assert_eq!(tcs.len(), 1);
        assert_eq!(tcs[0]["function"]["name"], "echo");
        let args: Value =
            serde_json::from_str(tcs[0]["function"]["arguments"].as_str().unwrap()).unwrap();
        assert_eq!(args["text"], r#"a]b}c"}"#);
    }
}
