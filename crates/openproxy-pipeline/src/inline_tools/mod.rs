pub mod hermes_json;
pub mod minimax_xml;
pub mod parser;
pub mod stream;
pub mod types;

#[cfg(test)]
#[path = "../../tests/unit/inline_tools__tests.rs"]
mod tests;

pub use hermes_json::HermesJsonParser;
pub use minimax_xml::MiniMaxXmlParser;
pub use parser::InlineToolParser;
pub use stream::InlineToolStreamExtractor;
pub use types::{ExtractedInlineTools, ParsedToolCall, generate_tool_call_id};

use openproxy_types::{OpenAIChoice, OpenAIResponse};
use serde_json::Value;

/// Enclosing tag pairs recognized by the inline tool extractor.
const ENCLOSING_TAG_PAIRS: &[(&str, &str)] = &[
    ("<tool_call", "</tool_call>"),
    ("<tool_calls", "</tool_calls>"),
    ("<function_calls", "</function_calls>"),
    ("<tools", "</tools>"),
    ("<tool", "</tool>"),
    ("<｜｜DSML｜｜ calls>", "</｜｜DSML｜｜ calls>"),
    ("<｜｜DSML｜｜ calls", "</｜｜DSML｜｜ calls>"),
    ("<｜DSML｜ calls>", "</｜DSML｜ calls>"),
    ("<｜DSML｜ calls", "</｜DSML｜ calls>"),
];

/// Strips the inline tool call blocks out of `content` and returns the
/// cleaned text alongside the parsed tool calls.
pub fn extract_inline_tools(content: &str) -> ExtractedInlineTools {
    let mut all_calls = Vec::new();
    let mut spans_to_remove: Vec<(usize, usize)> = Vec::new();

    let xml_parser = MiniMaxXmlParser::new();
    let json_parser = HermesJsonParser::new();

    // 1. Enclosing tag pairs, e.g. <tool_call>...</tool_call>.
    let mut cursor = 0;
    while cursor < content.len() {
        let remainder = &content[cursor..];
        let Some((open_tag_start, open_tag_end, close_tag)) =
            find_earliest_enclosing_block(remainder)
        else {
            break;
        };

        let abs_body_start = cursor + open_tag_end;
        let abs_open = cursor + open_tag_start;
        let open_tag = &content[abs_open..abs_body_start];
        let is_self_closing = open_tag[..open_tag.len().saturating_sub(1)]
            .trim_end()
            .ends_with('/');

        let (block_content, abs_close) = if is_self_closing {
            (open_tag, abs_body_start)
        } else {
            let after_open = &content[abs_body_start..];
            match find_ignore_ascii_case(after_open, close_tag) {
                Some(close_pos) => {
                    let body = &after_open[..close_pos];
                    let close = abs_body_start + close_pos + close_tag.len();
                    (body, close)
                }
                None => (after_open, content.len()),
            }
        };

        let parsed_calls = xml_parser
            .parse_block(block_content)
            .or_else(|| json_parser.parse_block(block_content));

        if let Some(calls) = parsed_calls {
            all_calls.extend(calls);
            spans_to_remove.push((abs_open, abs_close));
        }

        cursor = minimax_xml::advance_cursor(content, cursor, abs_close);
    }

    // 2. [TOOL_CALLS] blocks.
    cursor = 0;
    while cursor < content.len() {
        let remainder = &content[cursor..];
        let Some(pos) = find_ignore_ascii_case(remainder, "[TOOL_CALLS]") else {
            break;
        };

        let abs_start = cursor + pos;
        let after_marker = &content[abs_start + "[TOOL_CALLS]".len()..];

        if let Some(json_start_rel) = after_marker.find(['[', '{']) {
            let json_body = after_marker[json_start_rel..].trim_start();
            if let Some(calls) = json_parser.parse_block(json_body) {
                all_calls.extend(calls);
                spans_to_remove.push((abs_start, content.len()));
                break;
            }
        }

        cursor = minimax_xml::advance_cursor(content, cursor, abs_start + "[TOOL_CALLS]".len());
    }

    // 3. No enclosing tags: bare <invoke ...>...</invoke>, <function ...>.
    if spans_to_remove.is_empty() {
        let bare_calls = minimax_xml::parse_xml_invokes(content);
        if !bare_calls.is_empty() {
            let mut search_cursor = 0;
            while search_cursor < content.len() {
                let rem = &content[search_cursor..];
                let Some((start_rel, close_tag)) = find_bare_invoke_span(rem) else {
                    break;
                };
                let abs_start = search_cursor + start_rel;
                let body_start = match content[abs_start..].find('>') {
                    Some(p) => abs_start + p + 1,
                    None => break,
                };
                let open_tag = &content[abs_start..body_start];
                let is_self_closing = open_tag[..open_tag.len().saturating_sub(1)]
                    .trim_end()
                    .ends_with('/');
                let end = if is_self_closing {
                    body_start
                } else {
                    match find_ignore_ascii_case(&content[body_start..], close_tag) {
                        Some(cp) => body_start + cp + close_tag.len(),
                        None => content.len(),
                    }
                };
                spans_to_remove.push((abs_start, end));
                search_cursor = minimax_xml::advance_cursor(content, search_cursor, end);
            }
            all_calls = bare_calls;
        }
    }

    if spans_to_remove.is_empty() {
        return ExtractedInlineTools {
            clean_content: content.to_string(),
            tool_calls: Vec::new(),
        };
    }

    spans_to_remove.sort_by_key(|&(s, _)| s);
    let mut merged_spans: Vec<(usize, usize)> = Vec::new();
    for (start, end) in spans_to_remove {
        if let Some(last) = merged_spans.last_mut()
            && start <= last.1
        {
            last.1 = last.1.max(end);
            continue;
        }
        merged_spans.push((start, end));
    }

    let mut clean = String::with_capacity(content.len());
    let mut last_idx = 0;
    for (start, end) in merged_spans {
        if start > last_idx {
            let part = safe_slice(content, last_idx, start);
            if clean.ends_with(char::is_whitespace) && part.starts_with(char::is_whitespace) {
                clean.push_str(part.trim_start());
            } else {
                clean.push_str(part);
            }
        }
        last_idx = end;
    }
    if last_idx < content.len() {
        let part = safe_slice(content, last_idx, content.len());
        if clean.ends_with(char::is_whitespace) && part.starts_with(char::is_whitespace) {
            clean.push_str(part.trim_start());
        } else {
            clean.push_str(part);
        }
    }

    let trimmed = clean.trim().to_string();

    ExtractedInlineTools {
        clean_content: trimmed,
        tool_calls: all_calls,
    }
}

/// Strips dangling truncated inline-tool markers (for example `]<]minimax[>[` or
/// an unclosed `<tool_call` / `<invoke` fragment) when the upstream completion
/// stopped due to `finish_reason == "length"` without producing a valid tool call.
fn strip_truncated_inline_tool_tail(content: &str) -> Option<String> {
    const TRUNCATED_MARKERS: &[&str] = &[
        "]<]minimax[>[",
        "minimax:tool_call",
        "<tool_call",
        "<tool_calls",
        "<function_calls",
        "<invoke",
        "[TOOL_CALLS]",
    ];

    let lower = content.to_ascii_lowercase();
    let earliest = TRUNCATED_MARKERS
        .iter()
        .filter_map(|marker| lower.find(&marker.to_ascii_lowercase()))
        .min()?;

    Some(content[..earliest].trim_end().to_string())
}

pub fn extract_inline_tools_from_choice(choice: &mut OpenAIChoice) {
    if choice.message.role != "assistant" {
        return;
    }
    let raw_text = choice.message.extract_text();
    if raw_text.is_empty() {
        return;
    }
    let extracted = extract_inline_tools(&raw_text);
    if !extracted.has_tools() {
        if choice.finish_reason.as_deref() == Some("length")
            && let Some(cleaned) = strip_truncated_inline_tool_tail(&raw_text)
        {
            choice.message.content = if cleaned.is_empty() {
                None
            } else {
                Some(serde_json::Value::String(cleaned))
            };
        }
        return;
    }

    if extracted.clean_content.is_empty() {
        choice.message.content = None;
    } else {
        choice.message.content = Some(serde_json::Value::String(extracted.clean_content));
    }

    let mut existing_tools = choice.message.tool_calls.take().unwrap_or_default();
    for tc in extracted.tool_calls {
        existing_tools.push(tc.to_openai_value());
    }
    choice.message.tool_calls = Some(existing_tools);
    choice.finish_reason = Some("tool_calls".to_string());
}

pub fn extract_inline_tools_from_response(mut resp: OpenAIResponse) -> OpenAIResponse {
    for choice in &mut resp.choices {
        extract_inline_tools_from_choice(choice);
    }
    resp
}

/// JSON-value form of [`extract_inline_tools_from_response`].
///
/// The typed round-trip drops fields that `OpenAIResponse` does not model —
/// notably `raw_response_body`, which `ResponseAccumulator::finish` attaches to
/// every partial or empty stream for debugging. Recording that body after a
/// typed round-trip would silently discard it, so the recording path mutates
/// the value in place instead.
pub fn extract_inline_tools_from_response_value(mut val: Value) -> Value {
    let Some(choices) = val.get_mut("choices").and_then(Value::as_array_mut) else {
        return val;
    };
    for choice in choices {
        let is_length_truncated =
            choice.get("finish_reason").and_then(Value::as_str) == Some("length");
        let Some(message) = choice.get_mut("message").and_then(Value::as_object_mut) else {
            continue;
        };
        if message.get("role").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        let Some(content) = message.get("content").and_then(Value::as_str) else {
            continue;
        };
        if content.is_empty() {
            continue;
        }
        let extracted = extract_inline_tools(content);
        if !extracted.has_tools() {
            if is_length_truncated && let Some(cleaned) = strip_truncated_inline_tool_tail(content)
            {
                if cleaned.is_empty() {
                    message.insert("content".to_string(), Value::Null);
                } else {
                    message.insert("content".to_string(), Value::String(cleaned));
                }
            }
            continue;
        }
        if extracted.clean_content.is_empty() {
            message.insert("content".to_string(), Value::Null);
        } else {
            message.insert(
                "content".to_string(),
                Value::String(extracted.clean_content),
            );
        }
        let mut existing = message
            .remove("tool_calls")
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default();
        for tc in extracted.tool_calls {
            existing.push(tc.to_openai_value());
        }
        message.insert("tool_calls".to_string(), Value::Array(existing));
        if let Some(choice_obj) = choice.as_object_mut() {
            choice_obj.insert(
                "finish_reason".to_string(),
                Value::String("tool_calls".to_string()),
            );
        }
    }
    val
}

use crate::think_extractor::{find_ignore_ascii_case, safe_slice};
use minimax_xml::find_next_invoke_tag as find_bare_invoke_span;

fn find_earliest_enclosing_block(s: &str) -> Option<(usize, usize, &'static str)> {
    minimax_xml::find_earliest_open_close_tag(s, ENCLOSING_TAG_PAIRS)
}
