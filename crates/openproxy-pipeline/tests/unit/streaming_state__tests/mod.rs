use super::normalizer::{ReasoningNormalizer, ToolCallAccumulator};
use crate::streaming::{StreamAction, StreamingChunkStage};

mod fast_paths;
mod framed;
mod memory_regression;
mod nested_sse;

#[test]
fn test_reasoning_normalizer_stage_mutates_think_tags() {
    let mut normalizer = ReasoningNormalizer::new();
    let payload = r#"{"choices":[{"delta":{"content":"<think>reasoning</think>answer"}}]}"#;
    let action = normalizer.process_chunk(payload);
    let StreamAction::Mutate(mutated) = action else {
        panic!("expected StreamAction::Mutate, got {action:?}");
    };
    assert!(mutated.contains("\"reasoning_content\":\"reasoning\""));
    assert!(mutated.contains("\"content\":\"answer\""));
}

#[test]
fn test_reasoning_normalizer_stage_passthrough_clean_chunk() {
    let mut normalizer = ReasoningNormalizer::new();
    let payload = r#"{"choices":[{"delta":{"content":"clean chunk"}}]}"#;
    let action = normalizer.process_chunk(payload);
    assert_eq!(action, StreamAction::Passthrough);
}

#[test]
fn test_tool_call_accumulator_handles_fragments() {
    let mut acc = ToolCallAccumulator::new();
    let f1 = acc.process(0, "{\"location\":");
    assert_eq!(f1, "{\"location\":");
    let f2 = acc.process(0, " \"Paris\"}");
    assert_eq!(f2, " \"Paris\"}");
}

#[test]
fn test_decode_and_record_line_resets_event_type_on_empty_line() {
    let mut state = super::StreamingState::new(false);
    state.current_event_type = Some("content_block_start".to_string());

    let line1 = b"event: content_block_delta";
    let res1 = super::processor::decode_and_record_line(&mut state, line1);
    assert_eq!(res1, Some("event: content_block_delta"));
    assert_eq!(
        state.current_event_type.as_deref(),
        Some("content_block_start")
    );

    let comment = b": ping";
    let res_comment = super::processor::decode_and_record_line(&mut state, comment);
    assert!(res_comment.is_none());
    assert_eq!(
        state.current_event_type.as_deref(),
        Some("content_block_start")
    );

    let empty = b"";
    let res_empty = super::processor::decode_and_record_line(&mut state, empty);
    assert!(res_empty.is_none());
    assert!(state.current_event_type.is_none());

    state.current_event_type = Some("message_delta".to_string());
    let crlf = b"\r";
    let res_crlf = super::processor::decode_and_record_line(&mut state, crlf);
    assert!(res_crlf.is_none());
    assert!(state.current_event_type.is_none());
}

#[test]
fn test_anthropic_multi_event_stream_with_comments_and_empty_lines() {
    let raw_stream_lines: Vec<&[u8]> = vec![
        b": initial comment before any event",
        b"event: message_start",
        b"data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"role\":\"assistant\",\"content\":[],\"model\":\"claude-3\",\"stop_reason\":null,\"usage\":{\"input_tokens\":10,\"output_tokens\":0}}}",
        b"", // empty line delimiter
        b": keep-alive between events",
        b"", // consecutive empty line
        b"event: content_block_start",
        b": keep-alive inside event before data",
        b"data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}",
        b"\r", // CRLF empty line delimiter
        b"event: content_block_delta",
        b"data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Hello\"}}",
        b"",
        b": keep-alive",
        b"event: content_block_delta",
        b"data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\" world\"}}",
        b"",
        b"event: content_block_stop",
        b"data: {\"type\":\"content_block_stop\",\"index\":0}",
        b"",
        b": keep-alive",
        b"event: message_delta",
        b"data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"},\"usage\":{\"output_tokens\":5}}",
        b"",
        b"event: message_stop",
        b"data: {\"type\":\"message_stop\"}",
        b"",
        b": trailing comment",
    ];

    let mut state = super::StreamingState::new(false);
    let mut collected_chunks = Vec::new();
    let mut chunk_counter = 0;

    for line_bytes in raw_stream_lines {
        let decoded = super::processor::decode_and_record_line(&mut state, line_bytes);
        if line_bytes.is_empty() || *line_bytes == b"\r"[..] {
            assert!(
                state.current_event_type.is_none(),
                "empty line must reset current_event_type"
            );
            assert!(decoded.is_none());
            continue;
        }
        if line_bytes.starts_with(b":") {
            assert!(decoded.is_none(), "comment line must return None");
            continue;
        }

        let line = decoded.expect("non-empty non-comment line must be decoded");
        let payload_opt =
            crate::sse::parse_anthropic_sse_stream_line(line, &mut state.current_event_type)
                .expect("parse_anthropic_sse_stream_line must succeed");

        if let Some(payload) = payload_opt {
            chunk_counter += 1;
            let chunk_id = format!("chunk-{chunk_counter}");
            let mut idx_counter = state.tool_call_index_counter;
            let translated = crate::sse::translate_anthropic_sse_event(
                &payload,
                &chunk_id,
                1000,
                "claude-3",
                state.tool_use_acc_mut(),
                &mut idx_counter,
            )
            .expect("translation must succeed");
            state.tool_call_index_counter = idx_counter;
            if let Some(chunk) = translated {
                collected_chunks.push(chunk);
            }
        }
    }

    // message_start, two content_block_delta and message_delta.
    assert_eq!(
        collected_chunks.len(),
        4,
        "must collect exactly 4 translated chunks"
    );
    assert_eq!(
        collected_chunks[0].payload["choices"][0]["delta"]["role"]
            .as_str()
            .unwrap(),
        "assistant"
    );
    assert_eq!(
        collected_chunks[1].payload_value()["choices"][0]["delta"]["content"]
            .as_str()
            .unwrap(),
        "Hello"
    );
    assert_eq!(
        collected_chunks[2].payload_value()["choices"][0]["delta"]["content"]
            .as_str()
            .unwrap(),
        " world"
    );
    assert!(collected_chunks[3].done);
    assert_eq!(
        collected_chunks[3].payload["choices"][0]["finish_reason"]
            .as_str()
            .unwrap(),
        "stop"
    );
    assert_eq!(
        collected_chunks[3]
            .usage
            .as_ref()
            .unwrap()
            .completion_tokens,
        5
    );
    assert!(
        state.current_event_type.is_none(),
        "state must be clean after stream ends"
    );
}

fn setup_test_harness(
    sink: &crate::race_sink::StreamSink,
) -> (
    crate::Pipeline,
    openproxy_types::combos::Combo,
    openproxy_types::combos::ComboTarget,
    openproxy_types::models::Model,
    crate::PipelineRequest,
    crate::timeouts::Timeouts,
) {
    let (pool, conn_arc, _path) = crate::test_utils::fresh_pool();
    let master_key = std::sync::Arc::new(openproxy_db::secrets::MasterKey::generate().unwrap());
    let config = crate::test_utils::test_config(std::sync::Arc::clone(&master_key));
    let pipeline = crate::test_utils::test_pipeline_with_pool(pool, config);

    let (combo_id, _account_id) = {
        let conn = conn_arc.lock();
        crate::test_utils::seed_solo_combo_at_url(
            &conn,
            "prov-test",
            "https://example.com",
            &master_key,
        )
    };

    let combo = openproxy_types::combos::Combo {
        id: combo_id,
        name: "test-combo".to_string(),
        strategy: openproxy_types::combos::Strategy::Priority,
        race_size: 1,
        ..Default::default()
    };

    let target = openproxy_types::combos::ComboTarget {
        id: openproxy_types::ids::ComboTargetId(1),
        combo_id,
        provider_id: openproxy_types::ids::ProviderId::new("prov-test"),
        model_row_id: Some(openproxy_types::ids::ModelRowId(1)),
        priority_order: 1,
        ..Default::default()
    };

    let model = openproxy_types::models::Model {
        row_id: openproxy_types::ids::ModelRowId(1),
        provider_id: openproxy_types::ids::ProviderId::new("prov-test"),
        model_id: openproxy_types::ids::ModelId::new("m"),
        target_format: openproxy_types::TargetFormat::Openai,
        active: true,
        ..Default::default()
    };

    let (mut req, _rx) = crate::test_utils::make_request(combo_id);
    req.stream_sink = Some(sink.clone());

    let timeouts =
        crate::timeouts::Timeouts::from_config(&openproxy_types::config::TimeoutsConfig::default());

    (pipeline, combo, target, model, req, timeouts)
}

struct TestStreamHarness {
    pipeline: crate::Pipeline,
    combo: openproxy_types::combos::Combo,
    target: openproxy_types::combos::ComboTarget,
    model: openproxy_types::models::Model,
    req: crate::PipelineRequest,
    timeouts: crate::timeouts::Timeouts,
    started: std::time::Instant,
}

impl TestStreamHarness {
    fn new(sink: &crate::race_sink::StreamSink) -> Self {
        let (pipeline, combo, target, model, req, timeouts) = setup_test_harness(sink);
        Self {
            pipeline,
            combo,
            target,
            model,
            req,
            timeouts,
            started: std::time::Instant::now(),
        }
    }

    fn context<'a>(&'a self, sink: &'a crate::race_sink::StreamSink) -> super::StreamContext<'a> {
        super::StreamContext {
            req: &self.req,
            combo: &self.combo,
            target: &self.target,
            model: &self.model,
            target_format: openproxy_types::TargetFormat::Openai,
            sink,
            trace_id: "test-trace",
            chunk_id: "test-chunk",
            model_name: "m",
            started: self.started,
            attempt: 1,
            race_size: 1,
            created: 1000,
            connect_and_send_ms: 5,
            resolved_timeouts: &self.timeouts,
            proxy_url: None,
            proxy_status: None,
        }
    }
}

#[tokio::test]
async fn test_finish_chat_stream_terminal_done_received() {
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    let sink = crate::race_sink::StreamSink::direct(tx);
    let harness = TestStreamHarness::new(&sink);
    let ctx = harness.context(&sink);
    let mut state = super::StreamingState::new(false);
    state.set_meaningful_token_sent();
    assert!(!state.done_sent());

    let mut processor = super::processor::ChunkProcessor {
        state: &mut state,
        dispatcher: &harness.pipeline.dispatcher,
    };

    let res = processor.finish_chat_stream(&ctx).await;
    assert!(matches!(res, Ok(crate::streaming::ChunkEvent::Done)));
    assert!(processor.state.done_sent());

    let frame = rx.recv().await.expect("must receive terminal frame");
    assert_eq!(frame, crate::SSE_DONE_BYTES);
    assert!(
        rx.try_recv().is_err(),
        "must receive exactly 1 terminal frame"
    );
}

#[tokio::test]
async fn test_finish_chat_stream_flushes_pii_prior_to_terminal_done() {
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    let sink = crate::race_sink::StreamSink::direct(tx);
    let harness = TestStreamHarness::new(&sink);
    let ctx = harness.context(&sink);
    let mut state = super::StreamingState::new(false);

    let mut mapping = std::collections::HashMap::new();
    mapping.insert("[EMAIL_1]".to_string(), "alice@example.com".to_string());
    let mut pii = crate::pii::PiiRestorationStage::from_mapping(mapping);
    let partial_chunk = r#"{"choices":[{"delta":{"content":"prefix [EMAIL_"}}]}"#;
    pii.process_chunk(partial_chunk);
    state.pii_stage = Some(Box::new(pii));

    let mut processor = super::processor::ChunkProcessor {
        state: &mut state,
        dispatcher: &harness.pipeline.dispatcher,
    };

    let res = processor.finish_chat_stream(&ctx).await;
    assert!(matches!(res, Ok(crate::streaming::ChunkEvent::Done)));
    assert!(processor.state.done_sent());

    let frame1 = rx.recv().await.expect("must receive flushed PII frame");
    let frame1_str = std::str::from_utf8(&frame1).expect("valid utf8");
    assert!(frame1_str.starts_with("data: "));
    assert!(frame1_str.ends_with("\n\n"));
    assert!(frame1_str.contains("[EMAIL_"));

    let frame2 = rx.recv().await.expect("must receive terminal frame");
    assert_eq!(frame2, crate::SSE_DONE_BYTES);
    assert!(rx.try_recv().is_err(), "must receive exactly 2 frames");
}

#[tokio::test]
async fn test_finish_chat_stream_sink_lost_preserves_done_sent_false() {
    let (tx, _rx) = tokio::sync::mpsc::channel(16);
    let (race_sink, _tokens) = crate::race_sink::RaceSink::new(tx, 2);
    let winner = race_sink.handle(0);
    winner
        .send(bytes::Bytes::from_static(b"winner-first"))
        .await
        .expect("winner claim");

    let loser = race_sink.handle(1);
    let sink = crate::race_sink::StreamSink::Race(loser);

    let harness = TestStreamHarness::new(&sink);
    let ctx = harness.context(&sink);
    let mut state = super::StreamingState::new(false);
    state.set_meaningful_token_sent();
    assert!(!state.done_sent());

    let mut processor = super::processor::ChunkProcessor {
        state: &mut state,
        dispatcher: &harness.pipeline.dispatcher,
    };

    let res = processor.finish_chat_stream(&ctx).await;
    let Ok(crate::streaming::ChunkEvent::Return(boxed_res)) = res else {
        panic!("expected ChunkEvent::Return on StreamSinkError::Lost");
    };
    assert!(matches!(
        boxed_res.error,
        Some(openproxy_types::error::CoreError::RaceLost)
    ));
    assert!(
        !processor.state.done_sent(),
        "done_sent must remain false when sink returned Lost"
    );
}

#[cfg(test)]
mod reasoning_instrumentation;

#[test]
fn prefix_discount_is_client_only_and_keeps_raw_usage_for_recording() {
    let (tx, _rx) = tokio::sync::mpsc::channel(64);
    let sink = crate::race_sink::StreamSink::direct(tx);
    let (_pipeline, combo, target, model, mut req, timeouts) = setup_test_harness(&sink);
    req.active_system_prefix = Some("SYSTEM PREFIX ".repeat(64));
    let started = std::time::Instant::now();
    let ctx = crate::streaming_state::StreamContext {
        req: &req,
        combo: &combo,
        target: &target,
        model: &model,
        target_format: openproxy_types::TargetFormat::Anthropic,
        sink: &sink,
        trace_id: "trace-prefix",
        chunk_id: "chunk-prefix",
        model_name: "claude-test",
        started,
        attempt: 1,
        race_size: 1,
        created: 1000,
        connect_and_send_ms: 5,
        resolved_timeouts: &timeouts,
        proxy_url: None,
        proxy_status: None,
    };
    let mut state = super::StreamingState::new(false);
    super::processor::ChunkProcessor::sync_chunk_metadata_to_accumulator(
        &ctx,
        &mut state,
        Some(openproxy_types::message::OpenAIUsage {
            prompt_tokens: 5_000,
            completion_tokens: 30,
            total_tokens: 5_030,
            prompt_tokens_details: None,
        }),
        openproxy_types::UsagePresence::both(),
        None,
        false,
    );

    let raw = state.usage.clone().expect("raw upstream usage");
    let client = state.client_usage.clone().expect("client-facing usage");
    assert_eq!(
        raw.prompt_tokens, 5_000,
        "the recorded value must stay the raw upstream observation"
    );
    assert_eq!(raw.total_tokens, 5_030);
    assert!(
        client.prompt_tokens < raw.prompt_tokens,
        "the client view must discount the injected prefix"
    );
    assert_eq!(
        client.total_tokens,
        client.prompt_tokens + client.completion_tokens
    );
}

#[test]
fn stream_presence_merges_across_frames_and_keeps_raw_usage() {
    // Two frames from the probe: the first reports prompt+total only, the
    // second adds an explicit `completion_tokens: 0`. Presence must merge per
    // field and the raw recorded usage must never be rewritten by the
    // client-only prefix discount.
    let (tx, _rx) = tokio::sync::mpsc::channel(64);
    let sink = crate::race_sink::StreamSink::direct(tx);
    let (_pipeline, combo, target, model, mut req, timeouts) = setup_test_harness(&sink);
    req.active_system_prefix = Some("SYSTEM PREFIX ".repeat(64));
    let started = std::time::Instant::now();
    let ctx = crate::streaming_state::StreamContext {
        req: &req,
        combo: &combo,
        target: &target,
        model: &model,
        target_format: openproxy_types::TargetFormat::Openai,
        sink: &sink,
        trace_id: "trace-presence",
        chunk_id: "chunk-presence",
        model_name: "m",
        started,
        attempt: 1,
        race_size: 1,
        created: 1000,
        connect_and_send_ms: 5,
        resolved_timeouts: &timeouts,
        proxy_url: None,
        proxy_status: None,
    };
    let mut state = super::StreamingState::new(false);
    let partial = openproxy_types::UsagePresence {
        prompt: true,
        completion: false,
        total: true,
        cached: false,
    };
    super::processor::ChunkProcessor::sync_chunk_metadata_to_accumulator(
        &ctx,
        &mut state,
        Some(openproxy_types::message::OpenAIUsage {
            prompt_tokens: 17,
            completion_tokens: 0,
            total_tokens: 17,
            prompt_tokens_details: None,
        }),
        partial,
        None,
        false,
    );
    assert_eq!(state.usage_presence, partial);
    let first_client = state
        .client_usage
        .as_ref()
        .expect("client usage after first frame");
    assert_eq!(first_client.prompt_tokens, 0, "prefix discount applies");
    assert_eq!(
        state.usage.as_ref().expect("raw usage").prompt_tokens,
        17,
        "the recorded observation keeps the upstream prompt"
    );

    let complete = openproxy_types::UsagePresence {
        prompt: true,
        completion: true,
        total: true,
        cached: false,
    };
    super::processor::ChunkProcessor::sync_chunk_metadata_to_accumulator(
        &ctx,
        &mut state,
        Some(openproxy_types::message::OpenAIUsage {
            prompt_tokens: 17,
            completion_tokens: 0,
            total_tokens: 17,
            prompt_tokens_details: None,
        }),
        complete,
        None,
        false,
    );
    assert_eq!(
        state.usage_presence, complete,
        "the explicit zero adds the completion flag without clearing the others"
    );
    let raw = state.usage.clone().expect("raw usage");
    assert_eq!(raw.prompt_tokens, 17);
    assert_eq!(raw.completion_tokens, 0);
    assert_eq!(raw.total_tokens, 17);
}

#[test]
fn prefix_discount_never_raises_prompt_above_the_upstream_value() {
    // A heuristic prefix count larger than the observed prompt must clamp the
    // client view down to zero, never raise it back to the prefix estimate.
    let mut usage = openproxy_types::message::OpenAIUsage {
        prompt_tokens: 5,
        completion_tokens: 30,
        total_tokens: 35,
        prompt_tokens_details: None,
    };
    crate::dispatcher::translation::discount_client_prefix(&mut usage, 4_096);
    assert_eq!(usage.prompt_tokens, 0);
    assert_eq!(usage.completion_tokens, 30);
    assert_eq!(usage.total_tokens, 30);

    let mut exact = openproxy_types::message::OpenAIUsage {
        prompt_tokens: 40,
        completion_tokens: 2,
        total_tokens: 42,
        prompt_tokens_details: None,
    };
    crate::dispatcher::translation::discount_client_prefix(&mut exact, 10);
    assert_eq!(exact.prompt_tokens, 30);
    assert_eq!(exact.total_tokens, 32);
}

#[test]
fn test_normalizer_finalize_residual_passes_through_pii_and_sanitizer() {
    let mut normalizer = ReasoningNormalizer::new();
    // Leave an unclosed partial think tag in buffer so finalize() emits residual content.
    let action = normalizer.process_chunk(
        r#"{"choices":[{"index":0,"delta":{"content":"<think>secret thought about alex@fastmail.com"}}]}"#,
    );
    assert!(matches!(action, StreamAction::Mutate(_)));
    let _ = normalizer.process_chunk(r#"{"choices":[{"index":0,"delta":{"content":"</thin"}}]}"#);
    let residual = normalizer.finalize().expect("expected residual chunk");
    // Purging reasoning must drop a pure-reasoning residual chunk.
    assert_eq!(
        crate::response_sanitizer::sanitize_streaming_chunk(&residual, "requested-model", true),
        None
    );

    // Fragmented JSON sent to PiiRestorationStage returns StreamAction::Skip (must not be forwarded raw).
    let mut map = std::collections::HashMap::new();
    map.insert("alex@fastmail.com".to_string(), "real@corp.com".to_string());
    let mut stage = crate::pii::PiiRestorationStage::from_mapping(map);
    assert_eq!(stage.process_chunk(r#"{"incomplete":"#), StreamAction::Skip);
}

#[tokio::test]
async fn test_fail_stream_with_partial_marks_accumulator_partial() {
    let (tx, _rx) = tokio::sync::mpsc::channel(8);
    let sink = crate::race_sink::StreamSink::direct(tx);
    let harness = TestStreamHarness::new(&sink);
    let ctx = harness.context(&sink);
    let mut state = super::StreamingState::new(true);
    if let Some(acc) = state.acc.as_deref_mut() {
        acc.append_openai_raw(r#"{"choices":[{"delta":{"content":"partial output"}}]}"#);
    }

    let mut processor = super::processor::ChunkProcessor {
        state: &mut state,
        dispatcher: &harness.pipeline.dispatcher,
    };

    let err = openproxy_types::error::CoreError::UpstreamConnection("midstream reset".into());
    let event = processor.fail_stream_with_partial(&ctx, &err, 502).await;
    let crate::streaming::ChunkEvent::Return(boxed) = event else {
        panic!("expected ChunkEvent::Return from fail_stream_with_partial");
    };
    assert_eq!(boxed.status_code, 502);
    assert!(matches!(
        boxed.error,
        Some(openproxy_types::error::CoreError::MaskedUpstream { status: 502, .. })
    ));
    assert!(
        processor
            .state
            .acc
            .as_deref()
            .expect("accumulator present")
            .is_partial(),
        "fail_stream_with_partial must mark accumulator partial"
    );
}

#[tokio::test]
async fn test_handle_done_sentinel_prioritizes_race_lost_when_race_cancelled() {
    let (tx, _rx) = tokio::sync::mpsc::channel(8);
    let sink = crate::race_sink::StreamSink::direct(tx);
    let mut harness = TestStreamHarness::new(&sink);
    let race_token = openproxy_adapters::upstream::CancellationToken::new();
    race_token.cancel();
    harness.req.race_cancel = Some(race_token);

    let ctx = harness.context(&sink);
    let mut state = super::StreamingState::new(true);
    let mut processor = super::processor::ChunkProcessor {
        state: &mut state,
        dispatcher: &harness.pipeline.dispatcher,
    };

    let event = processor
        .handle_done_sentinel(&ctx)
        .await
        .expect("handle_done_sentinel ok");
    let crate::streaming::ChunkEvent::Return(boxed) = event else {
        panic!("expected ChunkEvent::Return(RaceLost) when race_cancel is active");
    };
    assert_eq!(boxed.status_code, 499);
    assert!(matches!(
        boxed.error,
        Some(openproxy_types::error::CoreError::Cancelled(
            openproxy_types::CancelReason::ClientDisconnected
        ))
    ));
}

#[tokio::test]
async fn test_flush_normalizer_residual_passes_unclosed_think_through_pii_and_sanitizer() {
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    let sink = crate::race_sink::StreamSink::direct(tx);
    let mut harness = TestStreamHarness::new(&sink);
    harness.combo.sanitize_response = Some(true);
    harness.combo.real_model_id = Some("public-model".into());

    let ctx = harness.context(&sink);
    let mut state = super::StreamingState::new(true);

    // Enter <think> mode and leave a partial closing tag in the normalizer buffer
    // so `normalizer.finalize()` emits a residual reasoning chunk on [DONE].
    let _ = state.normalizer.process_chunk(
        r#"{"id":"c1","object":"chat.completion.chunk","created":1,"model":"secret-upstream","choices":[{"index":0,"delta":{"content":"<think>thinking"}}]}"#,
    );
    let _ = state.normalizer.process_chunk(
        r#"{"id":"c1","object":"chat.completion.chunk","created":1,"model":"secret-upstream","choices":[{"index":0,"delta":{"content":"</thin"}}]}"#,
    );

    let mut mapping = std::collections::HashMap::new();
    mapping.insert("</thin".to_string(), "RESTORED_RESIDUAL".to_string());
    state.pii_stage = Some(Box::new(crate::pii::PiiRestorationStage::from_mapping(
        mapping,
    )));

    let mut processor = super::processor::ChunkProcessor {
        state: &mut state,
        dispatcher: &harness.pipeline.dispatcher,
    };

    let res = processor
        .handle_done_sentinel(&ctx)
        .await
        .expect("handle_done_sentinel ok");
    assert!(matches!(res, crate::streaming::ChunkEvent::Done));

    let mut frames = Vec::new();
    while let Ok(frame) = rx.try_recv() {
        frames.push(String::from_utf8_lossy(&frame).to_string());
    }
    assert!(
        frames.len() >= 2,
        "expected flushed residual frame(s) + [DONE], got {frames:?}"
    );
    assert_eq!(
        frames.last().map(String::as_str),
        Some(
            "data: [DONE]

"
        ),
        "terminal [DONE] must come after flushed residual"
    );
    let body_frames = frames[..frames.len() - 1].join("");
    assert!(
        body_frames.contains("RESTORED_RESIDUAL"),
        "flushed residual must pass through PiiRestorationStage: {body_frames}"
    );
    assert!(
        body_frames.contains("\"public-model\"") && !body_frames.contains("secret-upstream"),
        "flushed residual must pass through ResponseSanitizer: {body_frames}"
    );
}
