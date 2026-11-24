use super::FormattingStage;
use crate::context::{PipelineContext, ResolvedTarget};
use crate::test_utils::{make_request, test_config};
use openproxy_types::ids::{ComboId, ComboTargetId};
use openproxy_types::{ComboTarget, TargetFormat};
use serde_json::{Value, json};
use std::sync::Arc;

const PREFIX: &str = "Configured combo instructions";

fn fixture() -> (crate::Pipeline, Arc<openproxy_types::OpenAIRequest>) {
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE combo_target_system_prefixes (
            id INTEGER PRIMARY KEY, target_id INTEGER, name TEXT, criteria TEXT,
            system_text TEXT, active INTEGER, priority_order INTEGER, created_at TEXT
        );",
    )
    .unwrap();
    conn.execute(
        "INSERT INTO combo_target_system_prefixes VALUES (1, 42, 'style', 'any', ?1, 1, 0, 'now')",
        [PREFIX],
    )
    .unwrap();
    let mut config = test_config(Arc::new(openproxy_db::MasterKey::generate().unwrap()));
    config.adapters = Arc::new(openproxy_adapters::adapters::builtin_adapters());
    let pipeline = crate::Pipeline::new(Arc::new(parking_lot::Mutex::new(conn)), config);
    let request = serde_json::from_value(json!({
        "model": "prefix-test",
        "instructions": "Client instructions",
        "messages": [
            {"role": "developer", "content": "Client instructions"},
            {"role": "user", "content": [
                {"type": "text", "text": "Describe this"},
                {"type": "image_url", "image_url": {"url": "data:image/png;base64,YQ=="}}
            ]}
        ]
    }))
    .unwrap();
    (pipeline, Arc::new(request))
}

async fn format(
    ctx: &mut PipelineContext,
    target: ComboTarget,
    target_format: TargetFormat,
) -> bytes::Bytes {
    ctx.current_target = Some(ResolvedTarget {
        target,
        model: openproxy_types::models::Model {
            model_id: "test-model".into(),
            target_format,
            ..Default::default()
        },
        api_key: "test-token".into(),
        api_key_label: None,
        custom_meta: None,
    });
    let chain = crate::pipeline_chain![FormattingStage];
    let _ = chain.execute_nested(ctx).await;
    assert_eq!(ctx.target_format, Some(target_format));
    ctx.body_bytes.take().expect("formatted body")
}

#[tokio::test]
async fn configured_prefix_reaches_gemini_without_losing_client_instructions_or_media() {
    let (pipeline, request) = fixture();
    let (mut req, _disconnect) = make_request(ComboId(1));
    req.openai_request = request;
    let adapter_id = "gemini".into();
    let mut ctx = PipelineContext::new(req, pipeline);
    let target = ComboTarget {
        id: ComboTargetId(42),
        provider_id: adapter_id,
        ..Default::default()
    };
    let wire: Value =
        serde_json::from_slice(&format(&mut ctx, target, TargetFormat::Gemini).await).unwrap();
    let expected = format!("{PREFIX}\n\nClient instructions");
    assert_eq!(wire["systemInstruction"]["parts"][0]["text"], expected);
    assert_eq!(wire["contents"][0]["parts"][0]["text"], "Describe this");
    assert_eq!(
        wire["contents"][0]["parts"][1]["inlineData"]["data"],
        "YQ=="
    );
}

#[tokio::test]
async fn configured_prefix_reaches_responses_top_level_instructions() {
    let (pipeline, request) = fixture();
    let (mut req, _disconnect) = make_request(ComboId(1));
    req.openai_request = request;
    let mut ctx = PipelineContext::new(req, pipeline);
    let wire = format(
        &mut ctx,
        ComboTarget {
            id: ComboTargetId(42),
            provider_id: "codex".into(),
            ..Default::default()
        },
        TargetFormat::Responses,
    )
    .await;
    let wire: Value = serde_json::from_slice(&wire).unwrap();
    assert_eq!(
        wire["instructions"],
        format!("{PREFIX}\n\nClient instructions")
    );
    assert_eq!(
        wire["input"][0]["content"][0]["text"],
        "Client instructions"
    );
    assert_eq!(wire["input"][1]["content"][1]["type"], "input_image");
}

#[tokio::test]
async fn prefix_stays_with_its_target_across_races_and_fallbacks() {
    let (pipeline, request) = fixture();
    let (mut req, _disconnect) = make_request(ComboId(1));
    req.openai_request = Arc::clone(&request);
    let mut prefixed = PipelineContext::new(req, pipeline);
    let mut direct = prefixed.clone();
    let selected = ComboTarget {
        id: ComboTargetId(43),
        inherited_target_id: Some(ComboTargetId(42)),
        provider_id: "gemini".into(),
        ..Default::default()
    };
    let direct_target = ComboTarget {
        id: ComboTargetId(0),
        provider_id: "gemini".into(),
        ..Default::default()
    };
    let (combo_wire, direct_wire) = tokio::join!(
        format(&mut prefixed, selected, TargetFormat::Gemini),
        format(&mut direct, direct_target.clone(), TargetFormat::Gemini),
    );
    assert_eq!(prefixed.req.active_system_prefix.as_deref(), Some(PREFIX));
    assert!(direct.req.active_system_prefix.is_none());
    assert!(std::str::from_utf8(&combo_wire).unwrap().contains(PREFIX));
    assert!(!std::str::from_utf8(&direct_wire).unwrap().contains(PREFIX));
    let retried = format(&mut prefixed, direct_target, TargetFormat::Gemini).await;
    assert!(prefixed.req.active_system_prefix.is_none());
    assert_eq!(direct_wire, retried);
    assert_eq!(request.messages[0].extract_text(), "Client instructions");
}

#[tokio::test]
async fn configured_prefix_reaches_wrapped_and_native_payloads() {
    let (pipeline, request) = fixture();
    let (mut req, _disconnect) = make_request(ComboId(1));
    req.openai_request = request;
    let mut ctx = PipelineContext::new(req, pipeline);
    for (provider, target_format) in [
        ("openrouter", TargetFormat::Openai),
        ("claude-code", TargetFormat::Anthropic),
        ("atomesus", TargetFormat::Atomesus),
        ("commandcodego", TargetFormat::CommandCodeGo),
        ("laya", TargetFormat::SystemOne),
        ("devin", TargetFormat::Devin),
        ("kiro", TargetFormat::Openai),
    ] {
        let wire = format(
            &mut ctx,
            ComboTarget {
                id: ComboTargetId(42),
                provider_id: provider.into(),
                ..Default::default()
            },
            target_format,
        )
        .await;
        assert_eq!(
            wire.windows(PREFIX.len())
                .filter(|w| *w == PREFIX.as_bytes())
                .count(),
            1,
            "{provider}"
        );
        assert!(
            wire.windows("Client instructions".len())
                .any(|w| w == b"Client instructions"),
            "{provider}"
        );
        assert!(
            wire.windows("Describe this".len())
                .any(|w| w == b"Describe this"),
            "{provider}"
        );
    }
}

#[test]
fn prefix_preserves_roles_tools_and_multipart_context() {
    use super::prefix::with_system_prefix;
    let input = json!([
        {"role":"developer","content":[{"type":"text","text":"Original"}]},
        {"role":"assistant","tool_calls":[{"id":"call_1"}]},
        {"role":"tool","tool_call_id":"call_1","content":"Result"},
        {"role":"user","content":[{"type":"image_url","image_url":{"url":"https://example.test/image"}}]}
    ]);
    let messages: Vec<openproxy_types::OpenAIMessage> = serde_json::from_value(input).unwrap();
    let expected = serde_json::to_value(&messages).unwrap();
    let injected = with_system_prefix(&messages, Some(PREFIX));
    let wire = serde_json::to_value(&*injected).unwrap();
    assert_eq!(wire[0]["role"], "developer");
    assert_eq!(
        wire[0]["content"][0]["text"],
        format!("{PREFIX}\n\nOriginal")
    );
    assert_eq!(
        &wire.as_array().unwrap()[1..],
        &expected.as_array().unwrap()[1..]
    );
    let fallback = with_system_prefix(&messages[1..], Some(PREFIX));
    assert_eq!(fallback[0].role, "system");
    assert_eq!(fallback[0].extract_text(), PREFIX);
    assert_eq!(
        serde_json::to_value(&fallback[1..]).unwrap(),
        json!(&expected.as_array().unwrap()[1..])
    );
}
