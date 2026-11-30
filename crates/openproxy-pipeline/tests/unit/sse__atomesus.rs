use super::*;

#[test]
fn atomesus_parses_content_chunk() {
    let line = r#"data: {"type":"content","content":"Hola"}"#;
    let chunk = parse_atomesus_sse_line(line, "cmpl_1", 100, "atomesus")
        .unwrap()
        .unwrap();
    assert_eq!(
        chunk.payload_value()["choices"][0]["delta"]["content"].as_str(),
        Some("Hola")
    );
    assert!(chunk.has_content);
}

#[test]
fn atomesus_parses_thinking_chunk() {
    let line = r#"data: {"type":"thinking","content":"razonando..."}"#;
    let chunk = parse_atomesus_sse_line(line, "cmpl_1", 100, "atomesus")
        .unwrap()
        .unwrap();
    assert_eq!(
        chunk.payload_value()["choices"][0]["delta"]["reasoning_content"].as_str(),
        Some("razonando...")
    );
    assert_eq!(chunk.delta_reasoning.as_deref(), Some("razonando..."));
}

#[test]
fn atomesus_skips_heartbeat_and_comments() {
    let comment = ": ping";
    assert!(
        parse_atomesus_sse_line(comment, "cmpl_1", 100, "atomesus")
            .unwrap()
            .is_none()
    );
    let heartbeat = r#"data: {"type":"heartbeat"}"#;
    assert!(
        parse_atomesus_sse_line(heartbeat, "cmpl_1", 100, "atomesus")
            .unwrap()
            .is_none()
    );
}

#[test]
fn atomesus_malformed_json_returns_error() {
    // Malformed JSON surfaces as CoreError::Parse, matching every
    // other provider parser.
    let result = parse_atomesus_sse_line("data: {not valid json}", "cmpl_1", 100, "atomesus");
    assert!(result.is_err(), "malformed JSON should produce an error");
}
