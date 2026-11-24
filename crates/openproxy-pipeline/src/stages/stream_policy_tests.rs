use super::FormattingStage;
use super::formatting::{enforce_stream_body, resolve_upstream_streaming, stream_request_url};
use crate::context::{PipelineContext, ResolvedTarget};
use crate::test_utils::{make_request, test_config};
use openproxy_adapters::adapters::{CustomAdapter, ProviderAdapterConfig, ProviderAdapterEnum};
use openproxy_types::ids::{ComboId, ProviderId};
use openproxy_types::{AuthType, ProviderFormat, TargetFormat};
use std::sync::Arc;

#[test]
fn unary_is_a_veto_at_either_scope() {
    for model in [None, Some(false), Some(true)] {
        for provider in [None, Some(false), Some(true)] {
            assert_eq!(
                resolve_upstream_streaming(model, provider),
                model != Some(false) && provider != Some(false)
            );
        }
    }
}

#[test]
fn wrapper_forcing_or_stripping_cannot_override_policy() {
    for stream in [false, true] {
        for input in [
            r#"{"stream":true,"stream_options":{}}"#,
            r#"{"stream":false}"#,
            "{}",
        ] {
            let result = enforce_stream_body(
                bytes::Bytes::from_static(input.as_bytes()),
                TargetFormat::Openai,
                stream,
            )
            .unwrap();
            let body: serde_json::Value = serde_json::from_slice(&result).unwrap();
            assert_eq!(body["stream"], stream);
            if !stream {
                assert!(body.get("stream_options").is_none());
            }
        }
        let result = enforce_stream_body(
            bytes::Bytes::from_static(br#"{"params":{"stream":true},"threadId":"test"}"#),
            TargetFormat::CommandCodeGo,
            stream,
        )
        .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&result).unwrap();
        assert_eq!(body["params"]["stream"], stream);
        assert!(body.get("stream").is_none());
    }
}

#[test]
fn openai_chat_requests_billing_usage_without_losing_other_stream_options() {
    for (input, preserve_obfuscation) in [
        (r#"{"messages":[]}"#, false),
        (
            r#"{"messages":[],"stream_options":{"include_usage":false,"include_obfuscation":false}}"#,
            true,
        ),
        (r#"{"messages":[],"stream_options":null}"#, false),
    ] {
        let bytes = enforce_stream_body(
            bytes::Bytes::from_static(input.as_bytes()),
            TargetFormat::Openai,
            true,
        )
        .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["stream_options"]["include_usage"], true);
        if preserve_obfuscation {
            assert_eq!(body["stream_options"]["include_obfuscation"], false);
        }
    }
    let bytes = enforce_stream_body(
        bytes::Bytes::from_static(br#"{"conversationState":{"conversationId":"kiro"}}"#),
        TargetFormat::Openai,
        true,
    )
    .unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert!(body.get("stream_options").is_none());
}

#[test]
fn gemini_and_antigravity_unary_select_non_sse_rpc() {
    for url in [
        "https://example.com/models/test:streamGenerateContent?alt=sse",
        "https://example.com/v1internal:streamGenerateContent?key=test&alt=sse",
    ] {
        assert_eq!(stream_request_url(url.into(), true), url);
        let unary = stream_request_url(url.into(), false);
        assert!(unary.contains(":generateContent"));
        assert!(!unary.contains("alt=sse"));
        if url.contains("key=test") {
            assert!(unary.ends_with("?key=test"));
        }
    }
}

#[cfg(feature = "payments")]
#[test]
fn unary_client_receives_reported_usage_from_opt_in_upstream() {
    use crate::credits_gate::tests::{Harness, Upstream, UpstreamMode};
    use serde_json::json;

    crate::test_utils::run_with_big_stack(|| async {
        let upstream = Upstream::start(UpstreamMode::OptInUsage).await;
        let harness = Harness::start(&upstream, None, true);
        let (mut request, _cancel) = harness.request();
        assert!(!request.openai_request.stream);
        Arc::make_mut(&mut request.openai_request)
            .extra
            .insert("stream_options".into(), json!({"include_usage": false}));
        let result = harness.run_with_timeout(request).await;
        assert_eq!(result.status_code, 200, "{:?}", result.error);
        let body =
            serde_json::to_value(result.final_response.expect("folded SSE response")).unwrap();
        assert_eq!(body["choices"][0]["message"]["content"], "ok");
        assert_eq!(body["usage"]["prompt_tokens"], 78);
        assert_eq!(body["usage"]["completion_tokens"], 161);
        assert_eq!(body["usage"]["total_tokens"], 239);
        assert_eq!(body["usage"]["prompt_tokens_details"]["cached_tokens"], 12);

        let (request, mut chunks, _cancel) = harness.streaming_request();
        let request_id = request.request_id.to_string();
        let result = harness.run_with_timeout(request).await;
        assert_eq!(result.status_code, 200, "{:?}", result.error);
        let mut wire = String::new();
        while let Ok(chunk) = chunks.try_recv() {
            wire.push_str(std::str::from_utf8(&chunk).unwrap());
        }
        let frames: Vec<_> = wire
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .collect();
        assert_eq!(frames.last(), Some(&"[DONE]"));
        let usage: Vec<_> = frames
            .iter()
            .filter_map(|frame| serde_json::from_str::<serde_json::Value>(frame).ok())
            .filter_map(|frame| frame.get("usage").filter(|usage| !usage.is_null()).cloned())
            .collect();
        assert_eq!(usage, vec![body["usage"].clone()]);
        // The usage worker writes independently of the final downstream frame.
        use rusqlite::OptionalExtension;
        let recorded: (u32, u32, bool, bool) = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            async {
                loop {
                    let row = harness.pool.writer().query_row(
                        "SELECT prompt_tokens, completion_tokens, prompt_tokens_estimated, completion_tokens_estimated FROM usage WHERE request_id = ?1",
                        [&request_id],
                        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                    ).optional().unwrap();
                    if let Some(row) = row {
                        break row;
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
            },
        ).await.expect("usage worker persisted streaming usage");
        assert_eq!(recorded, (78, 161, false, false));
    });
}

#[tokio::test]
async fn formatting_stage_uses_policy_not_client_mode_or_sink() {
    let conn = Arc::new(parking_lot::Mutex::new(
        rusqlite::Connection::open_in_memory().unwrap(),
    ));
    for (format, target_format) in [
        (ProviderFormat::Openai, TargetFormat::Openai),
        (ProviderFormat::Anthropic, TargetFormat::Anthropic),
        (ProviderFormat::Responses, TargetFormat::Responses),
    ] {
        for model in [None, Some(false), Some(true)] {
            for provider in [None, Some(false), Some(true)] {
                let headers = provider
                    .map(|stream| {
                        vec![(
                            "X-OpenProxy-Stream-Mode".into(),
                            if stream { "stream" } else { "unary" }.into(),
                        )]
                    })
                    .unwrap_or_default();
                let adapter = ProviderAdapterEnum::Custom(Box::new(CustomAdapter::from_config(
                    ProviderAdapterConfig {
                        predictive_rate_limit_enabled: true,
                        id: ProviderId::new("policy-test"),
                        name: "policy-test".into(),
                        base_url: "http://127.0.0.1:1".into(),
                        auth_type: AuthType::None,
                        format,
                        extra_headers: headers,
                        anonymous_fallback: false,
                        rate_limit_scope: "none".into(),
                        allow_loopback: false,
                    },
                )));
                let mut config =
                    test_config(Arc::new(openproxy_db::MasterKey::generate().unwrap()));
                config.adapters = Arc::new(vec![adapter]);
                let pipeline = crate::Pipeline::new(Arc::clone(&conn), config);
                for client_stream in [false, true] {
                    for with_sink in [false, true] {
                        let (mut req, _disconnect) = make_request(ComboId(1));
                        Arc::make_mut(&mut req.openai_request).stream = client_stream;
                        if !with_sink {
                            req.stream_sink = None;
                        }
                        let mut ctx = PipelineContext::new(req, pipeline.clone());
                        ctx.current_target = Some(ResolvedTarget {
                            target: openproxy_types::ComboTarget {
                                provider_id: ProviderId::new("policy-test"),
                                ..Default::default()
                            },
                            model: openproxy_types::models::Model {
                                model_id: "test-model".into(),
                                target_format,
                                capabilities_json: model.map(|stream| {
                                    serde_json::json!({"streaming":stream})
                                        .to_string()
                                        .into_boxed_str()
                                }),
                                ..Default::default()
                            },
                            api_key: String::new(),
                            api_key_label: None,
                            custom_meta: None,
                        });
                        // The end-of-chain error is intentional: stop after the REAL stage
                        // and inspect the context that DispatchStage would consume.
                        let chain = crate::pipeline_chain![FormattingStage];
                        let _ = chain.execute_nested(&mut ctx).await;
                        let expected = model != Some(false) && provider != Some(false);
                        assert_eq!(ctx.is_streaming, Some(expected));
                        let body: serde_json::Value = serde_json::from_slice(
                            ctx.body_bytes.as_ref().expect("formatted body"),
                        )
                        .unwrap();
                        assert_eq!(
                            body["stream"], expected,
                            "format={format:?} model={model:?} provider={provider:?} client={client_stream} sink={with_sink}"
                        );
                    }
                }
            }
        }
    }
}
