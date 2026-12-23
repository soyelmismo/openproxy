use super::super::openai_to_anthropic;
use super::diagnostics::translate_anthropic_tool_choice_to_openai;
use super::identity::{
    CLAUDE_AGENT_SDK_IDENTITY, CLAUDE_CODE_CLI_IDENTITY, normalize_claude_client_identity,
};
use super::reverse::{anthropic_request_to_openai, map_openai_finish_reason_to_anthropic};
use openproxy_types::{OpenAIMessage, OpenAIRequest};
use serde_json::json;

#[test]
fn test_translate_anthropic_tool_choice_to_openai() {
    let anthropic_tc = json!({
        "type": "tool",
        "name": "get_weather"
    });

    let openai_tc = translate_anthropic_tool_choice_to_openai(anthropic_tc);

    assert_eq!(
        openai_tc,
        json!({
            "type": "function",
            "function": { "name": "get_weather" }
        })
    );

    let required_tc = json!({"type": "any"});
    assert_eq!(
        translate_anthropic_tool_choice_to_openai(required_tc),
        json!("required")
    );
}

#[test]
fn test_normalize_claude_client_identity() {
    assert_eq!(
        normalize_claude_client_identity(CLAUDE_AGENT_SDK_IDENTITY),
        CLAUDE_CODE_CLI_IDENTITY
    );
    let custom_prompt = "You are a specialized coding agent.";
    assert_eq!(
        normalize_claude_client_identity(custom_prompt),
        custom_prompt
    );
}

#[test]
fn test_openai_to_anthropic_response_format_json_schema_and_json_object() {
    use super::request::openai_to_anthropic;
    use openproxy_types::{OpenAIMessage, OpenAIRequest};

    let mut extra_schema = serde_json::Map::new();
    extra_schema.insert(
        "response_format".to_string(),
        json!({
            "type": "json_schema",
            "json_schema": {
                "name": "person",
                "strict": true,
                "schema": {
                    "type": "object",
                    "properties": { "name": { "type": "string" } },
                    "required": ["name"]
                }
            }
        }),
    );

    let req_schema = OpenAIRequest {
        model: "claude-sonnet-4-5".to_string(),
        messages: vec![OpenAIMessage {
            role: "user".to_string(),
            content: Some(json!("hi")),
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extra: serde_json::Map::new(),
        }],
        tools: None,
        tool_choice: None,
        user: None,
        extra: extra_schema,
        temperature: None,
        max_tokens: None,
        top_p: None,
        top_k: None,
        stream: false,
        stop: None,
    };

    let anthropic_schema = openai_to_anthropic(
        &req_schema,
        "claude-sonnet-4-5",
        &req_schema.messages,
        false,
    );
    assert_eq!(
        anthropic_schema.extra.get("output_config"),
        Some(&json!({
            "format": {
                "type": "json_schema",
                "schema": {
                    "type": "object",
                    "properties": { "name": { "type": "string" } },
                    "required": ["name"]
                }
            }
        }))
    );

    let mut extra_obj = serde_json::Map::new();
    extra_obj.insert(
        "response_format".to_string(),
        json!({ "type": "json_object" }),
    );
    let req_obj = OpenAIRequest {
        extra: extra_obj,
        ..req_schema
    };
    let anthropic_obj =
        openai_to_anthropic(&req_obj, "claude-sonnet-4-5", &req_obj.messages, false);
    assert_eq!(
        anthropic_obj.extra.get("output_config"),
        Some(&json!({
            "format": {
                "type": "json_schema",
                "schema": { "type": "object" }
            }
        }))
    );
}

#[test]
fn fable_messages_round_trip_preserves_adaptive_thinking_and_schema() {
    use crate::stages::profile_cloaking::{finalize_profile_request, wrap_profile_request_body};
    use openproxy_types::{ClientProfile, TargetFormat, context::ResolvedTarget};

    let incoming = serde_json::from_value(json!({
        "model": "combo:fable52", "max_tokens": 512,
        "messages": [{"role":"user", "content":"hi"}],
        "thinking": {"type":"adaptive", "display":"updates"},
        "output_config": {"effort":"high", "format":{"type":"json_schema","schema":{"type":"object"}}}
    })).unwrap();
    let req = anthropic_request_to_openai(incoming);
    for model in ["claude-fable-5", "claude-fable-5-1", "claude-fable-5-2"] {
        let out = openai_to_anthropic(&req, model, &req.messages, true);
        let mut target = ResolvedTarget::default();
        target.model.model_id = model.into();
        let profile = ClientProfile::ClaudeCode;
        let format = TargetFormat::Anthropic;
        let body = serde_json::to_vec(&out).unwrap().into();
        let wrapped = wrap_profile_request_body(body, profile, format, &target).unwrap();
        let wire =
            finalize_profile_request(wrapped, &mut vec![], profile, format, &target).unwrap();
        let wire: serde_json::Value = serde_json::from_slice(&wire).unwrap();
        assert_eq!(
            wire["thinking"],
            json!({"type":"adaptive","display":"updates"}),
            "{model}"
        );
        assert_eq!(wire["output_config"]["effort"], "high");
        assert_eq!(
            wire["output_config"]["format"]["schema"],
            json!({"type":"object"})
        );
        assert_eq!(wire["max_tokens"], 512);
    }
}

#[test]
fn fable_converts_effort_and_manual_budgets_without_raising_max_tokens() {
    for (model, input, expected) in [
        (
            "claude-fable-5-2",
            json!({"reasoning_effort":"high"}),
            "high",
        ),
        (
            "anthropic/claude-fable-5.2",
            json!({"reasoning":{"effort":"low"}}),
            "low",
        ),
        (
            "claude-fable-5.2-fast",
            json!({"thinking":{"type":"enabled","budget_tokens":8192}}),
            "medium",
        ),
        (
            "claude-fable-5-1",
            json!({"reasoning_effort":"32768"}),
            "max",
        ),
        (
            "claude-fable-5",
            json!({"thinking":{"type":"adaptive"},"output_config":{"effort":"xhigh"}}),
            "xhigh",
        ),
        (
            "claude-fable-latest",
            json!({"reasoning_effort":"low","thinking":{"type":"enabled","budget_tokens":16384}}),
            "low",
        ),
    ] {
        let req = OpenAIRequest {
            max_tokens: Some(512),
            extra: input.as_object().unwrap().clone(),
            ..Default::default()
        };
        let out = openai_to_anthropic(&req, model, &req.messages, false);
        assert_eq!(out.extra["thinking"], json!({"type":"adaptive"}), "{model}");
        assert_eq!(out.extra["output_config"]["effort"], expected, "{model}");
        assert_eq!(out.max_tokens, 512);
    }
}

#[test]
fn fable_omits_inactive_thinking_and_does_not_change_legacy_targets() {
    for input in [
        json!({}),
        json!({"thinking":{"type":"disabled"}}),
        json!({"reasoning_effort":"none"}),
    ] {
        let req = OpenAIRequest {
            extra: input.as_object().unwrap().clone(),
            ..Default::default()
        };
        let out = openai_to_anthropic(&req, "claude-fable-5-2", &req.messages, false);
        assert!(!out.extra.contains_key("thinking"));
        assert!(!out.extra.contains_key("output_config"));
    }
    let mut req = OpenAIRequest {
        model: "claude-fable-5-2".into(),
        ..Default::default()
    };
    req.extra.insert("reasoning_effort".into(), json!("high"));
    let legacy = openai_to_anthropic(&req, "claude-sonnet-4-5", &req.messages, false);
    assert_eq!(
        legacy.extra["thinking"],
        json!({"type":"enabled","budget_tokens":16384})
    );
    assert_eq!(legacy.max_tokens, 16384 + 1024);
}

#[test]
fn sonnet_5_5_requires_adaptive_or_between_tools_thinking() {
    for (model, input, expected_thinking, expected_effort) in [
        (
            "claude-sonnet-5-5",
            json!({"reasoning_effort": "high"}),
            json!({"type": "adaptive"}),
            Some("high"),
        ),
        (
            "anthropic/claude-sonnet-5.5",
            json!({"thinking": {"type": "enabled", "budget_tokens": 8192}}),
            json!({"type": "adaptive"}),
            Some("medium"),
        ),
        (
            "claude-sonnet-5-5",
            json!({"thinking": {"type": "adaptive", "display": "updates"}, "output_config": {"effort": "high"}}),
            json!({"type": "adaptive", "display": "updates"}),
            Some("high"),
        ),
        (
            "claude-sonnet-5-5",
            json!({"thinking": {"type": "between_tools"}}),
            json!({"type": "between_tools"}),
            None,
        ),
        (
            "claude-sonnet-5-5",
            json!({"thinking": {"type": "between_tools"}, "reasoning_effort": "low"}),
            json!({"type": "between_tools"}),
            Some("low"),
        ),
    ] {
        let req = OpenAIRequest {
            max_tokens: Some(512),
            extra: input.as_object().unwrap().clone(),
            ..Default::default()
        };
        let out = openai_to_anthropic(&req, model, &req.messages, false);
        assert_eq!(out.extra["thinking"], expected_thinking, "{model}: {input}");
        assert_eq!(
            out.extra
                .get("output_config")
                .and_then(|v| v.get("effort"))
                .and_then(|v| v.as_str()),
            expected_effort,
            "{model}: {input}"
        );
        assert_eq!(out.max_tokens, 512, "{model}: {input}");
    }
    for input in [
        json!({}),
        json!({"thinking": {"type": "disabled"}}),
        json!({"reasoning_effort": "none"}),
    ] {
        let req = OpenAIRequest {
            extra: input.as_object().unwrap().clone(),
            ..Default::default()
        };
        let out = openai_to_anthropic(&req, "claude-sonnet-5-5", &req.messages, false);
        assert!(!out.extra.contains_key("thinking"), "{input}");
        assert!(!out.extra.contains_key("output_config"), "{input}");
    }
}

#[test]
fn test_anthropic_thinking_sampling_constraints_text_format_and_tools() {
    let mut extra = serde_json::Map::new();
    extra.insert("reasoning_effort".to_string(), serde_json::json!("high"));
    extra.insert("text".to_string(), serde_json::json!({
        "format": {
            "type": "json_schema",
            "json_schema": { "schema": { "type": "object", "properties": { "a": { "type": "string" } } } }
        }
    }));

    let req = OpenAIRequest {
        model: "claude-sonnet-4-5".to_string(),
        messages: vec![OpenAIMessage {
            role: "user".to_string(),
            content: Some(serde_json::json!("hi")),
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extra: serde_json::Map::new(),
        }],
        temperature: Some(0.5),
        top_p: Some(0.8),
        top_k: Some(40),
        tools: Some(vec![
            serde_json::json!({"type": "bash_20250124", "name": "bash"}),
            serde_json::json!({"name": "flat_tool", "description": "desc", "input_schema": {"type": "object"}}),
        ]),
        extra,
        ..Default::default()
    };

    let anth = openai_to_anthropic(&req, "claude-sonnet-4-5", &req.messages, false);
    assert_eq!(anth.temperature, None);
    assert_eq!(anth.top_p, None);
    assert_eq!(anth.top_k, None);
    assert_eq!(anth.extra["output_config"]["format"]["type"], "json_schema");
    let tools = anth.tools.unwrap();
    assert_eq!(tools.len(), 2);
    assert_eq!(tools[0]["type"], "bash_20250124");
    assert_eq!(tools[1]["name"], "flat_tool");
}

#[test]
fn test_anthropic_reverse_preserves_thinking_effort_and_content_filter_refusal() {
    let mut extra_req = serde_json::Map::new();
    extra_req.insert(
        "thinking".to_string(),
        serde_json::json!({"type": "enabled", "budget_tokens": 4096}),
    );
    extra_req.insert(
        "output_config".to_string(),
        serde_json::json!({"effort": "high"}),
    );

    let anth_req = crate::translation::types::AnthropicRequest {
        model: "claude-sonnet-4-5".to_string(),
        messages: vec![],
        max_tokens: 1024,
        system: None,
        temperature: None,
        top_p: None,
        top_k: None,
        stop_sequences: None,
        tools: None,
        tool_choice: None,
        metadata: None,
        stream: false,
        extra: extra_req,
    };

    let openai_req = anthropic_request_to_openai(anth_req);
    assert_eq!(openai_req.extra["thinking"]["budget_tokens"], 4096);
    assert_eq!(openai_req.extra["reasoning_effort"], "high");
    assert_eq!(
        map_openai_finish_reason_to_anthropic(Some("content_filter")).as_deref(),
        Some("refusal")
    );
}

#[test]
fn test_translate_anthropic_tool_choice_auto_none_any_to_openai() {
    assert_eq!(
        translate_anthropic_tool_choice_to_openai(json!({"type": "auto"})),
        json!("auto")
    );
    assert_eq!(
        translate_anthropic_tool_choice_to_openai(json!({"type": "none"})),
        json!("none")
    );
    assert_eq!(
        translate_anthropic_tool_choice_to_openai(json!({"type": "any"})),
        json!("required")
    );
}

#[test]
fn test_openai_to_anthropic_preserves_output_config_effort() {
    let mut extra = serde_json::Map::new();
    extra.insert("reasoning_effort".to_string(), json!("high"));
    let req = OpenAIRequest {
        model: "claude-sonnet-4-5".to_string(),
        messages: vec![OpenAIMessage {
            role: "user".to_string(),
            content: Some(json!("hi")),
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extra: serde_json::Map::new(),
        }],
        extra,
        ..Default::default()
    };
    let anth = openai_to_anthropic(&req, "claude-sonnet-4-5", &req.messages, false);
    assert_eq!(anth.extra["output_config"]["effort"], "high");
}

#[test]
fn test_openai_response_to_anthropic_preserves_signed_thinking_array() {
    let resp = crate::translation::OpenAIResponse {
        id: "msg_1".to_string(),
        object: "chat.completion".to_string(),
        created: 0,
        model: "claude-sonnet-4-5".to_string(),
        choices: vec![crate::translation::Choice {
            index: 0,
            message: OpenAIMessage {
                role: "assistant".to_string(),
                content: Some(json!([
                    {"type": "thinking", "thinking": "hmm", "signature": "sig_123"},
                    {"type": "text", "text": "hello"}
                ])),
                name: None,
                tool_call_id: None,
                tool_calls: None,
                extra: serde_json::Map::new(),
            },
            finish_reason: Some("stop".to_string()),
        }],
        usage: None,
    };
    let anth = super::reverse::openai_response_to_anthropic(resp);
    assert_eq!(anth.content.len(), 2);
    assert_eq!(anth.content[0]["type"], "thinking");
    assert_eq!(anth.content[0]["signature"], "sig_123");
    assert_eq!(anth.content[1]["type"], "text");
    assert_eq!(anth.content[1]["text"], "hello");
}

#[test]
fn client_profile_sdk_identity_is_preserved_until_explicit_cloaking() {
    use openproxy_types::{ClientProfile, ResolvedTarget, TargetFormat};
    for system in [
        json!(CLAUDE_AGENT_SDK_IDENTITY),
        json!([{"type":"text", "text":CLAUDE_AGENT_SDK_IDENTITY}]),
    ] {
        let incoming = serde_json::from_value(json!({
            "model":"claude-fable-5-2", "max_tokens":64,"system":system,
            "messages":[{"role":"user","content":"hi"}]
        }))
        .unwrap();
        let req = anthropic_request_to_openai(incoming);
        assert_eq!(req.messages[0].extract_text(), CLAUDE_AGENT_SDK_IDENTITY);
        let out = openai_to_anthropic(&req, "claude-fable-5-2", &req.messages, true);
        let direct = serde_json::to_string(&out).unwrap();
        assert!(direct.contains(CLAUDE_AGENT_SDK_IDENTITY));
        assert!(!direct.contains(CLAUDE_CODE_CLI_IDENTITY));
        let mut target = ResolvedTarget::test("apikeyfan3", "claude-fable-5-2");
        target.model.client_profile = Some(ClientProfile::ClaudeCode);
        let wrapped = crate::stages::profile_cloaking::wrap_profile_request_body(
            direct.into(),
            target.client_profile().unwrap(),
            TargetFormat::Anthropic,
            &target,
        )
        .unwrap();
        let wire = std::str::from_utf8(&wrapped).unwrap();
        assert!(wire.contains(CLAUDE_CODE_CLI_IDENTITY));
        assert!(!wire.contains(CLAUDE_AGENT_SDK_IDENTITY));
    }
}
