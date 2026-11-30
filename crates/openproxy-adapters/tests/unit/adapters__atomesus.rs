use super::*;

fn dummy_resolved_target() -> openproxy_types::context::ResolvedTarget {
    openproxy_types::context::ResolvedTarget {
        target: openproxy_types::combos::ComboTarget {
            id: openproxy_types::ComboTargetId(1),
            combo_id: openproxy_types::ComboId(1),
            provider_id: openproxy_types::ProviderId::new("atomesus"),
            model_row_id: Some(openproxy_types::ModelRowId(1)),
            weight: 100,
            ..Default::default()
        },
        model: openproxy_types::Model {
            row_id: openproxy_types::ModelRowId(1),
            provider_id: openproxy_types::ProviderId::new("atomesus"),
            target_format: openproxy_types::TargetFormat::Atomesus,
            discovered_at: openproxy_types::now_unix_secs_str().into_boxed_str(),
            model_id: openproxy_types::ModelId::new("atomesus-1-5-fast"),
            model_type: "chat".into(),
            active: true,
            ..Default::default()
        },
        api_key: "dummy".to_string(),
        ..Default::default()
    }
}

#[test]
fn test_atomesus_wrap_request_body_model_stripping() {
    let adapter = AtomesusAdapter::new();
    let target = dummy_resolved_target();

    let body = bytes::Bytes::from(
        serde_json::json!({
            "messages": [{"role": "user", "content": "Hello"}]
        })
        .to_string(),
    );

    let res = adapter
        .wrap_request_body(
            body.clone(),
            TargetFormat::Atomesus,
            &ModelId::new("atomesus-1-5-fast"),
            &target,
        )
        .unwrap();

    let v: serde_json::Value = serde_json::from_slice(&res).unwrap();
    assert_eq!(v["model"], "atomesus-1-5");
    assert_eq!(v["mode"], "fast");

    let res_thinking = adapter
        .wrap_request_body(
            body,
            TargetFormat::Atomesus,
            &ModelId::new("cipher-thinking"),
            &target,
        )
        .unwrap();

    let v_thinking: serde_json::Value = serde_json::from_slice(&res_thinking).unwrap();
    assert_eq!(v_thinking["model"], "cipher");
    assert_eq!(v_thinking["mode"], "thinking");
}

#[test]
fn test_atomesus_wrap_request_body_prompt_fallback() {
    let adapter = AtomesusAdapter::new();
    let target = dummy_resolved_target();

    let body = bytes::Bytes::from(serde_json::json!({ "prompt": "Hello prompt" }).to_string());
    let res = adapter
        .wrap_request_body(
            body,
            TargetFormat::Atomesus,
            &ModelId::new("atomesus-1-5-fast"),
            &target,
        )
        .unwrap();

    let v: serde_json::Value = serde_json::from_slice(&res).unwrap();
    assert_eq!(v["message"], "Hello prompt");

    let empty_body = bytes::Bytes::from(serde_json::json!({}).to_string());
    let res_empty = adapter
        .wrap_request_body(
            empty_body,
            TargetFormat::Atomesus,
            &ModelId::new("atomesus-1-5-fast"),
            &target,
        )
        .unwrap();

    let v_empty: serde_json::Value = serde_json::from_slice(&res_empty).unwrap();
    assert_eq!(v_empty["message"], "");
}

#[test]
fn test_atomesus_wrap_request_body_formatting_and_passthrough() {
    let adapter = AtomesusAdapter::new();
    let target = dummy_resolved_target();

    // 1. Array content in messages & role formatting
    let body_messages = bytes::Bytes::from(
        serde_json::json!({
            "messages": [
                { "role": "system", "content": "Be concise" },
                { "role": "user", "content": [{"text": "Hello"}, {"text": "world"}] },
                { "role": "assistant", "content": "I am ready." }
            ]
        })
        .to_string(),
    );

    let res = adapter
        .wrap_request_body(
            body_messages,
            TargetFormat::Atomesus,
            &ModelId::new("atomesus-1-5-fast"),
            &target,
        )
        .unwrap();

    let v: serde_json::Value = serde_json::from_slice(&res).unwrap();
    let expected_msg =
        "[System Instructions]\nBe concise\n\nHello\nworld\n\n[Assistant]\nI am ready.";
    assert_eq!(v["message"], expected_msg);

    // 2. Pass-through when "message" key is already present
    let already_atomesus = bytes::Bytes::from(
        serde_json::json!({
            "message": "Custom direct message",
            "mode": "fast"
        })
        .to_string(),
    );

    let res_passthrough = adapter
        .wrap_request_body(
            already_atomesus.clone(),
            TargetFormat::Atomesus,
            &ModelId::new("atomesus-1-5-fast"),
            &target,
        )
        .unwrap();

    assert_eq!(res_passthrough, already_atomesus);
}

#[test]
fn test_atomesus_build_full_prompt_complex() {
    let adapter = AtomesusAdapter::new();
    let target = dummy_resolved_target();

    let body = bytes::Bytes::from(
        serde_json::json!({
            "messages": [
                { "role": "system", "content": "Be concise." },
                {
                    "role": "user",
                    "content": [
                        { "type": "text", "text": "Part 1" },
                        { "type": "text", "text": "Part 2" }
                    ]
                },
                { "role": "assistant", "content": "Understood." },
                { "role": "user", "content": "Next question" }
            ]
        })
        .to_string(),
    );

    let res = adapter
        .wrap_request_body(
            body,
            TargetFormat::Atomesus,
            &ModelId::new("atomesus-1-5-fast"),
            &target,
        )
        .expect("wrap_request_body failed");

    let v: serde_json::Value = serde_json::from_slice(&res).expect("json parse failed");
    let expected_msg = "[System Instructions]\nBe concise.\n\nPart 1\nPart 2\n\n[Assistant]\nUnderstood.\n\nNext question";
    assert_eq!(v["message"], expected_msg);
}

#[tokio::test]
async fn test_atomesus_fetch_models() {
    let adapter = AtomesusAdapter::new();
    let upstream = UpstreamClient::new();
    let models = adapter
        .fetch_models(&upstream, "dummy")
        .await
        .expect("fetch_models failed");

    assert!(!models.is_empty());
    let fast_model = models
        .iter()
        .find(|m| m.model_id.as_str() == "atomesus-1-5-fast")
        .expect("atomesus-1-5-fast missing");

    assert_eq!(fast_model.target_format, TargetFormat::Atomesus);
    assert_eq!(fast_model.family.as_deref(), Some("atomesus"));
    assert_eq!(fast_model.context_length, Some(128_000));
    assert_eq!(fast_model.max_output_tokens, Some(8_192));
}

#[test]
fn test_atomesus_wrap_request_body_plain_model_name() {
    let adapter = AtomesusAdapter::new();
    let target = dummy_resolved_target();

    let body = bytes::Bytes::from(serde_json::json!({ "prompt": "Plain model test" }).to_string());
    let res = adapter
        .wrap_request_body(
            body,
            TargetFormat::Atomesus,
            &ModelId::new("custom-model"),
            &target,
        )
        .expect("wrap_request_body failed");

    let v: serde_json::Value = serde_json::from_slice(&res).expect("json parse failed");
    assert_eq!(v["model"], "custom-model");
    assert_eq!(v["mode"], "thinking");
    assert_eq!(v["message"], "Plain model test");
}
