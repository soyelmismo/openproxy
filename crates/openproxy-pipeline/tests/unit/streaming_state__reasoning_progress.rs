use super::*;

/// Línea `event:` cruda, como la entrega `SseParser::next_line`.
fn ev(event: &str) -> String {
    format!("event: {event}")
}

/// Línea `data:` cruda, como la entrega `SseParser::next_line`.
fn dat(json: &str) -> String {
    format!("data: {json}")
}

/// Recorre el par real `event:` + `data:` y devuelve el probe de la
/// línea de datos.
fn probe_pair(event: &str, json: &str) -> Option<ReasoningProbe> {
    let mut p = ReasoningProgress::default();
    assert!(
        p.observe(&ev(event)).is_none(),
        "an event line never probes"
    );
    p.observe(&dat(json))
}

/// Evento del vendor con `thinking` vacío y estimación positiva.
const HIDDEN_JSON: &str =
    r#"{"index":0,"delta":{"type":"thinking_delta","thinking":"","estimated_tokens":120}}"#;

#[test]
fn hidden_progress_probe_keeps_only_metadata() {
    let probe =
        probe_pair("content_block_delta", HIDDEN_JSON).expect("hidden progress must be probed");
    assert!(probe.is_hidden_progress());
    assert!(!probe.is_visible_reasoning());
    assert_eq!(probe.delta_type, "thinking_delta");
    assert_eq!(probe.estimated_tokens, Some(120));
    assert_eq!(probe.thinking_len, 0);
    assert_eq!(probe.block_index, Some(0));
}

#[test]
fn visible_reasoning_reports_length_not_content() {
    let probe = probe_pair(
        "content_block_delta",
        r#"{"index":1,"delta":{"type":"thinking_delta","thinking":"secret chain of thought","estimated_tokens":7}}"#,
    )
    .expect("visible reasoning must be probed");
    assert!(probe.is_visible_reasoning());
    assert!(!probe.is_hidden_progress());
    // Solo la longitud queda en el probe.
    assert_eq!(probe.thinking_len, "secret chain of thought".len());
    assert!(!format!("{probe:?}").contains("secret chain"));
}

#[test]
fn text_delta_is_probed_as_control_group() {
    let probe = probe_pair(
        "content_block_delta",
        r#"{"index":2,"delta":{"type":"text_delta","text":"hola","estimated_tokens":9}}"#,
    )
    .expect("text delta must be probed");
    assert!(!probe.is_hidden_progress());
    assert!(!probe.is_visible_reasoning());
    assert_eq!(probe.delta_type, "text_delta");
    assert_eq!(probe.text_len, 4);
    // El texto real nunca queda en el probe.
    assert!(!format!("{probe:?}").contains("hola"));
}

#[test]
fn probe_requires_the_content_block_delta_event() {
    // El mismo payload bajo otro evento: el traductor tampoco lo
    // clasificaría como delta de contenido.
    for event in [
        "message_delta",
        "content_block_start",
        "content_block_stop",
        "message_start",
        "ping",
    ] {
        assert!(
            probe_pair(event, HIDDEN_JSON).is_none(),
            "hidden payload under `{event}` must not be probed"
        );
    }
}

#[test]
fn probe_ignores_non_reasoning_delta_types() {
    for json in [
        r#"{"index":0,"delta":{"type":"input_json_delta","partial_json":"{}"}}"#,
        r#"{"index":0,"delta":{"type":"signature_delta","signature":"abc"}}"#,
        r#"{"index":0,"delta":{"type":"citations_delta","citation":{}}}"#,
    ] {
        assert!(
            probe_pair("content_block_delta", json).is_none(),
            "non-reasoning delta must not be probed: {json}"
        );
    }
}

#[test]
fn probe_ignores_non_delta_events() {
    for (event, json) in [
        ("message_stop", r#"{"type":"message_stop"}"#),
        ("content_block_stop", r#"{"index":0}"#),
        (
            "content_block_start",
            r#"{"index":0,"content_block":{"type":"thinking"}}"#,
        ),
        (
            "message_delta",
            r#"{"delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":42}}"#,
        ),
    ] {
        assert!(
            probe_pair(event, json).is_none(),
            "`{event}` must not be probed"
        );
    }
}

#[test]
fn probe_rejects_malformed_and_missing_payloads() {
    let mut p = ReasoningProgress::default();
    assert!(p.observe(&ev("content_block_delta")).is_none());
    // JSON malformado: el probe falla en silencio, sin entrar en pánico.
    assert!(
        p.observe(&dat(
            r#"{"index":0,"delta":{"type":"thinking_delta","thinking":}}"#
        ))
        .is_none()
    );
    // Payload vacío.
    assert!(p.observe("data: ").is_none());
    // Línea sin separador evento/data.
    assert!(p.observe("content_block_delta").is_none());
    // Tipo de delta ausente.
    assert!(
        p.observe(&dat(r#"{"index":0,"delta":{"thinking":"x"}}"#))
            .is_none()
    );
    // JSON que no es objeto.
    assert!(p.observe(&dat("[1,2,3]")).is_none());
}

#[test]
fn empty_line_resets_the_tracked_event() {
    let mut p = ReasoningProgress::default();
    assert!(p.observe(&ev("content_block_delta")).is_none());
    assert!(p.delta_pending);
    // Delimitador en blanco entre eventos (Anthropic lo emite siempre;
    // en producción lo filtra `decode_and_record_line`).
    assert!(p.observe("").is_none());
    assert!(!p.delta_pending);
    assert!(
        p.observe(&dat(HIDDEN_JSON)).is_none(),
        "a data line after the blank delimiter carries no event"
    );
}

#[test]
fn data_line_consumes_the_event_once() {
    // Emparejamiento de un solo uso: el traductor resuelve una línea
    // `data:` tras el delimitador como `unknown` y la descarta, así que
    // el probe tampoco debe contarla. Sin el `take()`, un segundo
    // `data:` con el mismo payload se contaría dos veces.
    let mut p = ReasoningProgress::default();
    assert!(p.observe(&ev("content_block_delta")).is_none());
    let probe = p.observe(&dat(HIDDEN_JSON)).expect("first data probes");
    p.record(&probe, 1);
    assert!(!p.delta_pending, "the event must be consumed");
    assert!(
        p.observe(&dat(HIDDEN_JSON)).is_none(),
        "a bare data line after consumption carries no event"
    );
    assert_eq!(p.hidden_events, 1, "the duplicate must not be counted");
}

#[test]
fn oversized_event_name_is_dropped_like_the_parser() {
    // Un evento oversized nunca iguala a `content_block_delta`, así que
    // queda fuera por la comparación exacta, como en el parser.
    let mut p = ReasoningProgress::default();
    let huge = format!("event: {}", "x".repeat(4096));
    assert!(p.observe(&huge).is_none());
    assert!(!p.delta_pending);
    assert!(p.observe(&dat(HIDDEN_JSON)).is_none());
}

#[test]
fn event_line_without_space_is_not_tracked() {
    // El parser real exige `"event: "` con espacio; `event:foo` cae por
    // el fallthrough sin tocar el evento en curso. El probe iguala esa
    // semántica en vez de ser más permisivo.
    let mut p = ReasoningProgress::default();
    assert!(p.observe("event:content_block_delta").is_none());
    assert!(!p.delta_pending);
    assert!(p.observe(&dat(HIDDEN_JSON)).is_none());
}

#[test]
fn oversized_line_is_ignored() {
    let mut p = ReasoningProgress::default();
    assert!(p.observe(&ev("content_block_delta")).is_none());
    let huge = format!("data: {{\"pad\":\"{}\"}}", "y".repeat(MAX_PROBE_LINE_BYTES));
    assert!(p.observe(&huge).is_none());
}

#[test]
fn probe_ignores_non_positive_estimates() {
    // 0, negativo, string, null, ausente y fuera de i64 no afirman
    // progreso.
    for json in [
        r#"{"index":0,"delta":{"type":"thinking_delta","thinking":"","estimated_tokens":0}}"#,
        r#"{"index":0,"delta":{"type":"thinking_delta","thinking":"","estimated_tokens":-5}}"#,
        r#"{"index":0,"delta":{"type":"thinking_delta","thinking":"","estimated_tokens":"120"}}"#,
        r#"{"index":0,"delta":{"type":"thinking_delta","thinking":"","estimated_tokens":null}}"#,
        r#"{"index":0,"delta":{"type":"thinking_delta","thinking":""}}"#,
        // u64::MAX no cabe en el `i64` que lee el traductor.
        r#"{"index":0,"delta":{"type":"thinking_delta","thinking":"","estimated_tokens":18446744073709551615}}"#,
    ] {
        let probe =
            probe_pair("content_block_delta", json).expect("the delta itself is still probed");
        assert!(
            !probe.is_hidden_progress(),
            "no positive estimate must not count as hidden progress: {json}"
        );
        assert_eq!(probe.estimated_tokens, None, "estimate dropped: {json}");
    }
}

#[test]
fn counters_are_saturating_and_content_free() {
    // 2^53 - 1: cabe en u64, en i64 y en el i64 que lee el traductor.
    const BIG: i64 = 9_007_199_254_740_991;
    let json = format!(
        r#"{{"index":3,"delta":{{"type":"thinking_delta","thinking":"","estimated_tokens":{BIG}}}}}"#
    );
    let mut progress = ReasoningProgress::default();
    let hidden = probe_pair("content_block_delta", &json).expect("probe");
    assert!(hidden.is_hidden_progress());
    progress.record(&hidden, 10);
    progress.record(&hidden, 20);

    assert_eq!(progress.hidden_events, 2);
    // La suma crece sin desbordar.
    assert_eq!(progress.estimated_tokens_sum, (BIG as u64) * 2);
    assert_eq!(progress.first_activity_ms, Some(10));
    assert_eq!(progress.first_block_index, Some(3));
    assert!(progress.saw_reasoning());
    assert!(!format!("{progress:?}").contains("thinking"));

    // Saturación real: un acumulador ya cerca de u64::MAX no hace panic
    // por overflow en debug, satura.
    let mut near_max = ReasoningProgress {
        estimated_tokens_sum: u64::MAX - 1,
        ..Default::default()
    };
    near_max.record(&hidden, 30);
    assert_eq!(near_max.hidden_events, 1);
    assert_eq!(near_max.estimated_tokens_sum, u64::MAX);
}

#[test]
fn counters_separate_hidden_from_visible_and_text() {
    let visible_json = r#"{"index":0,"delta":{"type":"thinking_delta","thinking":"pensando","estimated_tokens":9}}"#;
    let text_json = r#"{"index":0,"delta":{"type":"text_delta","text":"respuesta"}}"#;

    let mut progress = ReasoningProgress::default();
    let hidden = probe_pair("content_block_delta", HIDDEN_JSON).expect("probe");
    let visible = probe_pair("content_block_delta", visible_json).expect("probe");
    let text = probe_pair("content_block_delta", text_json).expect("probe");

    progress.record(&hidden, 1);
    progress.record(&visible, 2);
    progress.record(&text, 3);

    assert_eq!(progress.hidden_events, 1);
    assert_eq!(progress.visible_reasoning_events, 1);
    assert_eq!(progress.text_delta_events, 1);
    assert_eq!(progress.ping_events, 0);
    // El texto normal no aporta estimaciones: un `estimated_tokens` en
    // un text_delta no es una señal de razonamiento.
    assert_eq!(progress.estimated_tokens_sum, 120);
    assert_eq!(progress.first_activity_ms, Some(1));
    assert_eq!(progress.first_block_index, Some(0));
}

#[test]
fn ping_is_counted_apart_from_reasoning() {
    let mut progress = ReasoningProgress::default();
    assert!(progress.observe(&ev("ping")).is_none());
    assert!(progress.observe(&dat(r#"{"type": "ping"}"#)).is_none());
    assert!(progress.observe(&ev("ping")).is_none());

    assert_eq!(progress.ping_events, 2);
    assert_eq!(progress.hidden_events, 0);
    assert_eq!(progress.text_delta_events, 0);
    assert!(
        !progress.saw_reasoning(),
        "a ping must never look like reasoning activity"
    );
}

#[test]
fn full_hidden_stream_records_first_activity_once() {
    let mut progress = ReasoningProgress::default();
    for (i, json) in [
        r#"{"index":0,"delta":{"type":"thinking_delta","thinking":"","estimated_tokens":120}}"#,
        r#"{"index":0,"delta":{"type":"thinking_delta","thinking":"","estimated_tokens":80}}"#,
        r#"{"index":1,"delta":{"type":"thinking_delta","thinking":"","estimated_tokens":40}}"#,
    ]
    .into_iter()
    .enumerate()
    {
        let probe = probe_pair("content_block_delta", json).expect("probe");
        progress.record(&probe, 100 + i as u64);
        // Delimitador en blanco que emite Anthropic entre eventos.
        assert!(progress.observe("").is_none());
    }

    assert_eq!(progress.hidden_events, 3);
    assert_eq!(progress.estimated_tokens_sum, 240);
    assert_eq!(
        progress.first_activity_ms,
        Some(100),
        "first activity is stamped once, at the first event"
    );
    assert_eq!(progress.first_block_index, Some(0));
}
