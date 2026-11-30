use super::*;

#[test]
fn test_deepseek_harness_payload() {
    let raw = r#"{
        "model":"nerd",
        "input":[
            {
                "role":"system",
                "content":"Create a concise title for an AI coding-assistant session."
            },
            {
                "role":"user",
                "content":[{"type":"input_text","text":"Generate the session title"}]
            }
        ],
        "stream":true,
        "prompt_cache_key":"session-123",
        "store":false,
        "max_output_tokens":64
    }"#;

    let req: ResponsesRequest = serde_json::from_str(raw).expect("parse deepseek payload");
    assert_eq!(req.model, "nerd");
    assert_eq!(req.max_output_tokens, Some(64));
    assert!(req.stream);
    assert_eq!(req.input.len(), 2);

    match &req.input[0] {
        ResponsesInputItem::Message { role, content } => {
            assert_eq!(role, "system");
            match content {
                ResponsesContent::Plain(text) => {
                    assert_eq!(
                        text,
                        "Create a concise title for an AI coding-assistant session."
                    );
                }
                _ => panic!("expected Plain content"),
            }
        }
        _ => panic!("expected Message item"),
    }

    match &req.input[1] {
        ResponsesInputItem::Message { role, content } => {
            assert_eq!(role, "user");
            match content {
                ResponsesContent::Parts(parts) => {
                    assert_eq!(parts.len(), 1);
                    assert_eq!(parts[0]["type"], "input_text");
                    assert_eq!(parts[0]["text"], "Generate the session title");
                }
                _ => panic!("expected Parts content"),
            }
        }
        _ => panic!("expected Message item"),
    }
}

#[test]
fn test_bare_string_input() {
    let raw = r#"{"model":"nerd","input":"tell me a joke"}"#;
    let req: ResponsesRequest = serde_json::from_str(raw).expect("parse bare string input");
    assert_eq!(req.input.len(), 1);
    match &req.input[0] {
        ResponsesInputItem::Message { role, content } => {
            assert_eq!(role, "user");
            match content {
                ResponsesContent::Plain(t) => assert_eq!(t, "tell me a joke"),
                _ => panic!("expected Plain"),
            }
        }
        _ => panic!("expected Message"),
    }
}

#[test]
fn test_responses_input_reasoning() {
    let raw = r#"{
        "model": "gpt-5",
        "input": [
            {
                "type": "reasoning",
                "content": [
                    { "type": "reasoning_text", "text": "Analyzing the multi-turn prompt..." }
                ],
                "summary": []
            }
        ]
    }"#;
    let req: ResponsesRequest = serde_json::from_str(raw).expect("parse reasoning input");
    assert_eq!(req.input.len(), 1);
    match &req.input[0] {
        ResponsesInputItem::Reasoning { .. } => {
            assert_eq!(
                req.input[0].reasoning_text().as_deref(),
                Some("Analyzing the multi-turn prompt...")
            );
        }
        _ => panic!("expected Reasoning item"),
    }
}

#[test]
fn test_responses_input_item_deserialize_all_variants_heuristics_and_unknown() {
    // 1) Plain string item -> Message { role: "user", content: Plain(_) }
    let s_item: ResponsesInputItem =
        serde_json::from_str(r#""hello plain""#).expect("plain string item");
    assert!(matches!(
        s_item,
        ResponsesInputItem::Message { ref role, content: ResponsesContent::Plain(ref t) }
            if role == "user" && t == "hello plain"
    ));

    // 2) Case-insensitive explicit `type` tags
    let msg_ci: ResponsesInputItem =
        serde_json::from_str(r#"{"type":"MESSAGE","role":"assistant","content":"hi"}"#)
            .expect("case-insensitive message");
    assert!(matches!(
        msg_ci,
        ResponsesInputItem::Message { ref role, content: ResponsesContent::Plain(ref t) }
            if role == "assistant" && t == "hi"
    ));

    let fc_ci: ResponsesInputItem = serde_json::from_str(
        r#"{"type":"FUNCTION_CALL","call_id":"c1","name":"search","arguments":"{\"q\":1}"}"#,
    )
    .expect("case-insensitive function_call");
    assert!(matches!(
        fc_ci,
        ResponsesInputItem::FunctionCall { ref call_id, ref name, ref arguments }
            if call_id == "c1" && name == "search" && arguments == r#"{"q":1}"#
    ));

    let fco_ci: ResponsesInputItem =
        serde_json::from_str(r#"{"type":"Function_Call_Output","call_id":"c1","output":"ok"}"#)
            .expect("case-insensitive function_call_output");
    assert!(matches!(
        fco_ci,
        ResponsesInputItem::FunctionCallOutput { ref call_id, ref output }
            if call_id == "c1" && output == "ok"
    ));

    // 3) Typeless heuristic branches (no `type` key)
    let role_only: ResponsesInputItem =
        serde_json::from_str(r#"{"role":"developer","content":"be brief"}"#)
            .expect("typeless role");
    assert!(matches!(
        role_only,
        ResponsesInputItem::Message { ref role, content: ResponsesContent::Plain(ref t) }
            if role == "developer" && t == "be brief"
    ));

    let typeless_fco: ResponsesInputItem =
        serde_json::from_str(r#"{"call_id":"c2","output":"done"}"#)
            .expect("typeless function_call_output");
    assert!(matches!(
        typeless_fco,
        ResponsesInputItem::FunctionCallOutput { ref call_id, ref output }
            if call_id == "c2" && output == "done"
    ));

    let typeless_fc: ResponsesInputItem =
        serde_json::from_str(r#"{"id":"c3","name":"calc","arguments":"{}"}"#)
            .expect("typeless function_call");
    assert!(matches!(
        typeless_fc,
        ResponsesInputItem::FunctionCall { ref call_id, ref name, .. }
            if call_id == "c3" && name == "calc"
    ));

    let typeless_enc: ResponsesInputItem =
        serde_json::from_str(r#"{"encrypted_content":"abc123"}"#)
            .expect("typeless encrypted_content reasoning");
    assert!(matches!(typeless_enc, ResponsesInputItem::Reasoning { .. }));

    let typeless_summary: ResponsesInputItem =
        serde_json::from_str(r#"{"id":"r1","summary":[{"text":"thought"}]}"#)
            .expect("typeless summary+id reasoning");
    assert!(matches!(
        typeless_summary,
        ResponsesInputItem::Reasoning { id: Some(ref id), .. } if id == "r1"
    ));

    // 4) Fallbacks to Unknown: unknown `type`, unrecognised object, JSON primitives
    let unk_type: ResponsesInputItem =
        serde_json::from_str(r#"{"type":"future_item","x":1}"#).expect("unknown type");
    assert!(matches!(unk_type, ResponsesInputItem::Unknown));

    let unk_obj: ResponsesInputItem =
        serde_json::from_str(r#"{"foo":"bar"}"#).expect("unknown object");
    assert!(matches!(unk_obj, ResponsesInputItem::Unknown));

    for prim in ["123", "true", "null", "[1,2]"] {
        let item: ResponsesInputItem = serde_json::from_str(prim).expect("primitive");
        assert!(
            matches!(item, ResponsesInputItem::Unknown),
            "expected Unknown for primitive {prim}"
        );
    }
}
