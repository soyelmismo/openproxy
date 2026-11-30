use super::*;

fn parse_commandcode_sse_to_unary(
    body_str: &str,
    model_name: &str,
) -> Result<openproxy_types::OpenAIResponse> {
    crate::sse::parse_sse_stream_to_openai_response(
        openproxy_types::TargetFormat::CommandCodeGo,
        body_str,
        model_name,
    )
}

#[test]
fn test_parse_commandcode_text_delta() {
    let mut state = CommandCodeSseState::default();
    let line = r#"data: {"type":"text-delta","textDelta":"Hello world"}"#;
    let chunk = parse_commandcode_sse_line(line, "chunk_1", 1000, "claude", &mut state)
        .unwrap()
        .unwrap();

    assert_eq!(
        chunk.payload_value()["choices"][0]["delta"]["content"].as_str(),
        Some("Hello world")
    );
    assert!(chunk.has_content);
}

#[test]
fn test_parse_commandcode_reasoning_delta() {
    let mut state = CommandCodeSseState::default();
    let line = r#"data: {"type":"reasoning-delta","textDelta":"Thinking..."}"#;
    let chunk = parse_commandcode_sse_line(line, "chunk_1", 1000, "claude", &mut state)
        .unwrap()
        .unwrap();

    assert_eq!(
        chunk.payload_value()["choices"][0]["delta"]["reasoning_content"].as_str(),
        Some("Thinking...")
    );
    assert_eq!(chunk.delta_reasoning.as_deref(), Some("Thinking..."));
}

#[test]
fn test_parse_commandcode_tool_calls_stream() {
    let mut state = CommandCodeSseState::default();
    let l1 = r#"data: {"type":"tool-input-start","id":"call_123","name":"calc"}"#;
    let c1 = parse_commandcode_sse_line(l1, "chunk_1", 1000, "claude", &mut state)
        .unwrap()
        .unwrap();
    assert_eq!(c1.delta_tool_calls.len(), 1);
    assert_eq!(c1.delta_tool_calls[0]["function"]["name"], "calc");

    let l2 = r#"data: {"type":"tool-input-delta","id":"call_123","delta":"{\"a\":1}"}"#;
    let c2 = parse_commandcode_sse_line(l2, "chunk_2", 1000, "claude", &mut state)
        .unwrap()
        .unwrap();
    assert_eq!(c2.delta_tool_calls.len(), 1);
    assert_eq!(c2.delta_tool_calls[0]["function"]["arguments"], "{\"a\":1}");

    let l3 = r#"data: {"type":"tool-call","id":"call_123","name":"calc","input":{"a":1}}"#;
    let c3 = parse_commandcode_sse_line(l3, "chunk_3", 1000, "claude", &mut state).unwrap();
    assert!(c3.is_none(), "tool-call after deltas must be deduplicated");
}

#[test]
fn test_parse_commandcode_tool_calls_unary_dedup() {
    let stream = "data: {\"type\":\"tool-input-start\",\"id\":\"call_99\",\"name\":\"delegate_task\"}\n\
                  data: {\"type\":\"tool-input-delta\",\"id\":\"call_99\",\"delta\":\"{\\\"action\\\":\\\"list\\\"}\"}\n\
                  data: {\"type\":\"tool-call\",\"id\":\"call_99\",\"name\":\"delegate_task\",\"input\":{\"action\":\"list\"}}\n\
                  data: {\"type\":\"finish\",\"finishReason\":\"tool_calls\"}\n\
                  data: [DONE]\n";
    let resp = parse_commandcode_sse_to_unary(stream, "muse-spark").unwrap();
    let tc = &resp.choices[0].message.tool_calls.as_ref().unwrap()[0];
    assert_eq!(
        tc["function"]["arguments"].as_str().unwrap(),
        "{\"action\":\"list\"}",
        "arguments must not be duplicated into duplicated action list"
    );
}

#[test]
fn test_parse_commandcode_finish() {
    let mut state = CommandCodeSseState::default();
    let line = r#"data: {"type":"finish","finishReason":"stop","usage":{"promptTokens":12,"completionTokens":34,"totalTokens":46}}"#;
    let chunk = parse_commandcode_sse_line(line, "chunk_1", 1000, "claude", &mut state)
        .unwrap()
        .unwrap();

    assert_eq!(
        chunk.payload["choices"][0]["finish_reason"].as_str(),
        Some("stop")
    );
    assert!(chunk.done);
    let usage = chunk.usage.unwrap();
    assert_eq!(usage.prompt_tokens, 12);
    assert_eq!(usage.completion_tokens, 34);
    assert_eq!(usage.total_tokens, 46);
}

#[test]
fn test_parse_commandcode_sse_to_unary() {
    let stream = "data: {\"type\":\"reasoning-delta\",\"textDelta\":\"Hmm\"}\n\
                  data: {\"type\":\"text-delta\",\"textDelta\":\"Answer\"}\n\
                  data: {\"type\":\"finish\",\"finishReason\":\"stop\"}\n\
                  data: [DONE]\n";
    let resp = parse_commandcode_sse_to_unary(stream, "claude-sonnet-5").unwrap();
    assert_eq!(resp.model, "claude-sonnet-5");
    assert_eq!(
        resp.choices[0]
            .message
            .content
            .as_ref()
            .and_then(Value::as_str),
        Some("Answer")
    );
    assert_eq!(resp.choices[0].finish_reason.as_deref(), Some("stop"));
    assert_eq!(
        resp.choices[0]
            .message
            .extra
            .get("reasoning_content")
            .and_then(Value::as_str),
        Some("Hmm")
    );
}

#[test]
fn test_parse_commandcode_raw_ndjson() {
    let stream = "{\"type\":\"text-delta\",\"text\":\"Hello from raw NDJSON\"}\n\
                  {\"type\":\"finish\",\"finishReason\":\"stop\",\"totalUsage\":{\"promptTokens\":10,\"outputTokens\":5}}\n";
    let resp = parse_commandcode_sse_to_unary(stream, "muse").unwrap();
    assert_eq!(
        resp.choices[0]
            .message
            .content
            .as_ref()
            .and_then(Value::as_str),
        Some("Hello from raw NDJSON")
    );
    assert_eq!(resp.choices[0].finish_reason.as_deref(), Some("stop"));
    let usage = resp.usage.unwrap();
    assert_eq!(usage.prompt_tokens, 10);
    assert_eq!(usage.completion_tokens, 5);
    assert_eq!(usage.total_tokens, 15);
}

#[test]
fn test_parse_commandcode_real_world_muse_spark_stream() {
    let stream = "{\"type\":\"start\"}\n\
                  {\"type\":\"start-step\",\"request\":{\"body\":{\"model\":\"meta/muse-spark-1.3-contributor\"}}}\n\
                  {\"type\":\"text-start\"}\n\
                  {\"type\":\"text-delta\",\"text\":\"Hey, I'm here. What\"}\n\
                  {\"type\":\"text-delta\",\"text\":\" are we working on?\"}\n\
                  {\"type\":\"text-end\"}\n\
                  {\"type\":\"finish-step\",\"finishReason\":\"length\",\"usage\":{\"inputTokens\":7312,\"outputTokens\":16,\"totalTokens\":7328}}\n\
                  {\"type\":\"finish\",\"finishReason\":\"length\",\"totalUsage\":{\"inputTokens\":7312,\"outputTokens\":16,\"totalTokens\":7328}}\n\
                  {\"type\":\"provider-metadata\",\"providerMetadata\":{}}\n";
    let resp = parse_commandcode_sse_to_unary(stream, "meta/muse-spark-1.3-contributor").unwrap();
    assert_eq!(resp.model, "meta/muse-spark-1.3-contributor");
    assert_eq!(
        resp.choices[0]
            .message
            .content
            .as_ref()
            .and_then(Value::as_str),
        Some("Hey, I'm here. What are we working on?")
    );
    assert_eq!(resp.choices[0].finish_reason.as_deref(), Some("length"));
    let usage = resp.usage.unwrap();
    assert_eq!(usage.prompt_tokens, 7312);
    assert_eq!(usage.completion_tokens, 16);
    assert_eq!(usage.total_tokens, 7328);
}

#[test]
fn test_parse_commandcode_finish_step_only() {
    let stream = "{\"type\":\"start\"}\n\
                  {\"type\":\"text-delta\",\"text\":\"Short text\"}\n\
                  {\"type\":\"finish-step\",\"finishReason\":\"stop\",\"usage\":{\"promptTokens\":5,\"completionTokens\":2,\"totalTokens\":7}}\n";
    let resp = parse_commandcode_sse_to_unary(stream, "claude").unwrap();
    assert_eq!(resp.choices[0].finish_reason.as_deref(), Some("stop"));
    let usage = resp.usage.unwrap();
    assert_eq!(usage.total_tokens, 7);
}

#[test]
fn test_parse_commandcode_empty_content_with_length_finish() {
    let stream = "{\"type\":\"start\"}\n\
                  {\"type\":\"finish-step\",\"finishReason\":\"length\",\"usage\":{\"inputTokens\":100,\"outputTokens\":16}}\n\
                  {\"type\":\"finish\",\"finishReason\":\"length\",\"totalUsage\":{\"inputTokens\":100,\"outputTokens\":16}}\n";
    let resp = parse_commandcode_sse_to_unary(stream, "muse-spark").unwrap();
    assert_eq!(resp.choices[0].finish_reason.as_deref(), Some("length"));
    assert!(
        resp.choices[0]
            .message
            .content
            .as_ref()
            .is_none_or(Value::is_null)
    );
}

#[test]
fn test_parse_commandcode_streaming_finish_step_then_finish_single_terminal() {
    let mut state = CommandCodeSseState::default();
    let step_line = "{\"type\":\"finish-step\",\"finishReason\":\"length\",\"usage\":{\"inputTokens\":100,\"outputTokens\":16}}";
    let chunk_step =
        parse_commandcode_sse_line(step_line, "c1", 1000, "muse-spark", &mut state).unwrap();
    assert!(chunk_step.is_none());
    assert_eq!(state.last_finish_step_reason.as_deref(), Some("length"));

    let finish_line = "{\"type\":\"finish\",\"finishReason\":\"length\",\"totalUsage\":{\"inputTokens\":100,\"outputTokens\":16}}";
    let chunk_finish =
        parse_commandcode_sse_line(finish_line, "c1", 1000, "muse-spark", &mut state)
            .unwrap()
            .unwrap();
    assert!(chunk_finish.done);
    assert_eq!(chunk_finish.stop_reason.as_deref(), Some("length"));
    assert_eq!(
        chunk_finish.payload["choices"][0]["finish_reason"].as_str(),
        Some("length")
    );
}

#[test]
fn test_parse_commandcode_error_event() {
    let mut state = CommandCodeSseState::default();
    let err_line = "{\"type\":\"error\",\"message\":\"Rate limit exceeded\"}";
    let res = parse_commandcode_sse_line(err_line, "c1", 1000, "claude", &mut state);
    let Err(err) = res else {
        panic!("expected error result");
    };
    let err_str = err.to_string();
    assert!(err_str.contains("Rate limit exceeded"));
}

#[test]
fn test_parse_commandcode_truly_empty_stream_has_none_finish_reason() {
    let stream = "{\"type\":\"start\"}\n\
                  {\"type\":\"start-step\"}\n";
    let resp = parse_commandcode_sse_to_unary(stream, "empty-model").unwrap();
    // No content or finish event: finish_reason stays None so
    // is_empty_response catches the turn.
    assert_eq!(resp.choices[0].finish_reason, None);
    assert!(
        resp.choices[0]
            .message
            .content
            .as_ref()
            .is_none_or(Value::is_null)
    );
    assert!(crate::dispatcher::unary::is_empty_response(&resp));
}
