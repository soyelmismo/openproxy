#[test]
fn streaming_state_and_light_counter_layout_guards() {
    let light_counter_size = std::mem::size_of::<super::super::StreamLightCounter>();
    assert!(
        light_counter_size <= 32,
        "StreamLightCounter grew beyond 32 bytes (got {light_counter_size})"
    );

    let streaming_state_size = std::mem::size_of::<super::super::StreamingState>();
    assert!(
        streaming_state_size <= 1280,
        "StreamingState grew beyond 1280 bytes (got {streaming_state_size}): keep format_state boxed"
    );
}

/// Regression contract (Round 2): when `StreamingState` runs with
/// `is_recording = false` (`acc = None`) and receives `raw_payload` chunks plus
/// a terminal `done` chunk backed by `raw_payload` (`payload: Value::Null`),
/// `light_counter` must record `has_content == true` and `completion_chars > 0`
/// and the terminal payload must still be delivered to the client before `[DONE]`.
#[tokio::test]
async fn translated_done_chunk_raw_payload_and_light_counter() {
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    let sink = crate::race_sink::StreamSink::direct(tx);
    let harness = super::TestStreamHarness::new(&sink);
    let ctx = harness.context(&sink);

    let mut state = super::super::StreamingState::new(false);
    assert!(
        state.acc.is_none(),
        "non-recording stream must not allocate ResponseAccumulator"
    );

    // Simulate a prior raw_payload text delta recorded via light_counter.
    let delta_chunk = crate::sse::make_text_delta("c1", 1, "test-model", "hello ", false);
    assert!(delta_chunk.raw_payload.is_some() && delta_chunk.payload.is_null());
    let delta_json = delta_chunk.into_json_string();
    state.light_counter.record_chunk(&delta_json, true);

    // Terminal translated chunk backed by `raw_payload` with `payload: Value::Null`.
    let mut done_chunk = crate::sse::make_text_delta("c1", 1, "test-model", "final answer", false);
    done_chunk.done = true;
    assert!(done_chunk.raw_payload.is_some() && done_chunk.payload.is_null());

    let mut processor = super::super::processor::ChunkProcessor {
        state: &mut state,
        dispatcher: &harness.pipeline.dispatcher,
    };
    let res = processor
        .handle_translated_done(&ctx, done_chunk)
        .await
        .expect("handle_translated_done ok");
    assert!(matches!(res, crate::streaming::ChunkEvent::Done));

    assert!(
        state.light_counter.has_content,
        "light_counter.has_content must be true after raw_payload terminal chunk"
    );
    assert!(
        state.light_counter.completion_chars >= "hello final answer".len(),
        "light_counter.completion_chars must include both delta and terminal raw_payload text (got {})",
        state.light_counter.completion_chars
    );

    let mut frames = Vec::new();
    while let Ok(frame) = rx.try_recv() {
        frames.push(String::from_utf8_lossy(&frame).to_string());
    }
    assert!(
        frames.iter().any(|f| f.contains("final answer")),
        "terminal raw_payload chunk must not be dropped as null: {frames:?}"
    );
    assert_eq!(
        frames.last().map(String::as_str),
        Some("data: [DONE]\n\n"),
        "stream must terminate with [DONE]"
    );
}
