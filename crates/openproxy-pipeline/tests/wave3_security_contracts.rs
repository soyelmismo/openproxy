//! Wave 3 adversarial security and contract integration tests for `openproxy-pipeline`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use bytes::Bytes;
use futures_util::StreamExt;
use http::{HeaderMap, HeaderName, HeaderValue};
use openproxy_pipeline::inline_tools::stream::InlineToolStreamExtractor;
use openproxy_pipeline::message_threads::{MessageThreadKey, MessageThreadRegistry};
use openproxy_pipeline::redact::{
    REDACTED_PLACEHOLDER, redact_btreemap_sensitive, redact_sensitive_headers,
};
use openproxy_pipeline::sse::{ResponsesSseState, parse_responses_sse_stream_line};
use openproxy_pipeline::streaming::{StreamAction, StreamingChunkStage};
use openproxy_pipeline::translation::sse::OpenAIToAnthropicSseStream;
use openproxy_types::OpenAIMessage;
use openproxy_types::ids::{AccountId, ApiKeyId};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;

fn user_msg(text: &str) -> OpenAIMessage {
    OpenAIMessage {
        role: "user".to_string(),
        content: Some(Value::String(text.to_string())),
        name: None,
        tool_call_id: None,
        tool_calls: None,
        extra: serde_json::Map::default(),
    }
}

#[test]
fn message_thread_registry_isolates_tenants_and_accounts() {
    let registry = MessageThreadRegistry::new();
    let tenant_1_acc_1 = MessageThreadKey::new(ApiKeyId(1), Some(AccountId(10)), "shared-session");
    let tenant_2_acc_1 = MessageThreadKey::new(ApiKeyId(2), Some(AccountId(10)), "shared-session");
    let tenant_1_acc_2 = MessageThreadKey::new(ApiKeyId(1), Some(AccountId(20)), "shared-session");

    let turn1 = vec![user_msg("hi")];
    let turn2 = vec![user_msg("hi"), user_msg("leak prior context")];

    registry.record_success(tenant_1_acc_1.clone(), None, &turn1, "msg_tenant_1_secret");

    // Cross-tenant isolation: identical session id and prefix must never resolve Tenant 1's thread.
    assert_eq!(registry.plan_continuation(&tenant_2_acc_1, &turn2), None);
    // Cross-account isolation: same tenant on another upstream account must not reuse thread id.
    assert_eq!(registry.plan_continuation(&tenant_1_acc_2, &turn2), None);

    // Tenant 2 mutating its own key must not invalidate or degrade Tenant 1.
    registry.invalidate(&tenant_2_acc_1);
    registry.mark_stateless(&tenant_2_acc_1);
    assert!(registry.should_opt_in_synthetic_threads(&tenant_1_acc_1));
    assert_eq!(
        registry.plan_continuation(&tenant_1_acc_1, &turn2),
        Some(("msg_tenant_1_secret".to_string(), 1))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn message_thread_registry_bounded_capacity_under_concurrent_tasks() {
    const MAX_ENTRIES: usize = 16;
    let registry = Arc::new(MessageThreadRegistry::with_max_entries(MAX_ENTRIES));
    let mut handles = Vec::new();

    for worker in 0..8u64 {
        let reg = Arc::clone(&registry);
        handles.push(tokio::spawn(async move {
            let turn1 = vec![user_msg("hello")];
            for i in 0..32u64 {
                let key = MessageThreadKey::new(
                    ApiKeyId((worker + 1) as i64),
                    Some(AccountId(1)),
                    format!("sess-{worker}-{i}"),
                );
                reg.record_success(key, None, &turn1, &format!("msg-{worker}-{i}"));
                // Concurrent eviction is lock-free across shards, so allow brief slack only while
                // multiple writers race, then assert strict steady-state bound after join.
                assert!(reg.len() <= MAX_ENTRIES + 8);
            }
        }));
    }

    for h in handles {
        h.await.expect("worker task must not panic");
    }

    // Trigger one final serialized insert to enforce the exact cap if concurrent inserts raced.
    let final_key = MessageThreadKey::new(ApiKeyId(99), Some(AccountId(1)), "sess-final");
    registry.record_success(final_key.clone(), None, &[user_msg("hello")], "msg-final");
    assert!(
        registry.len() <= MAX_ENTRIES,
        "registry length {} exceeded max_entries {MAX_ENTRIES}",
        registry.len()
    );
    assert_eq!(
        registry.plan_continuation(&final_key, &[user_msg("hello"), user_msg("follow-up")]),
        Some(("msg-final".to_string(), 1))
    );
}

#[test]
fn redact_sensitive_headers_and_btreemap_cover_all_auth_variants() {
    let sensitive_cases = [
        ("authorization", "Bearer sk-lower"),
        ("AUTHORIZATION", "Bearer sk-upper"),
        ("AuThOrIzAtIoN", "Bearer sk-mixed"),
        ("x-authorization", "Bearer x-lower"),
        ("X-AUTHORIZATION", "Bearer x-upper"),
        ("X-AuThOrIzAtIoN", "Bearer x-mixed"),
        ("x-auth-sign", "sig-lower"),
        ("X-AUTH-SIGN", "sig-upper"),
        ("X-Auth-Sign", "sig-mixed"),
        ("x-api-key", "key-lower"),
        ("X-API-KEY", "key-upper"),
        ("X-Api-Key", "key-mixed"),
    ];
    let benign_cases = [
        ("content-type", "application/json"),
        ("x-request-id", "req-12345"),
        ("user-agent", "openproxy-contract-test/1.0"),
    ];

    // 1. BTreeMap preserves original key casing while redacting every sensitive variant.
    let mut btree = BTreeMap::new();
    for (k, v) in sensitive_cases.iter().chain(benign_cases.iter()) {
        btree.insert((*k).to_string(), (*v).to_string());
    }
    let redacted_map = redact_btreemap_sensitive(btree);
    for (k, _) in sensitive_cases {
        assert_eq!(
            redacted_map.get(k).map(String::as_str),
            Some(REDACTED_PLACEHOLDER),
            "expected BTreeMap header `{k}` to be redacted"
        );
    }
    for (k, v) in benign_cases {
        assert_eq!(
            redacted_map.get(k).map(String::as_str),
            Some(v),
            "benign BTreeMap header `{k}` must not be altered"
        );
    }

    // 2. http::HeaderMap (lowercases keys per HTTP/2 spec) redacts all sensitive headers.
    let mut header_map = HeaderMap::new();
    for (k, v) in [
        ("authorization", "Bearer sk-secret"),
        ("x-authorization", "Bearer x-secret"),
        ("x-auth-sign", "hmac-secret"),
        ("x-api-key", "api-secret"),
        ("content-type", "application/json"),
        ("x-request-id", "req-999"),
    ] {
        header_map.insert(
            HeaderName::from_bytes(k.as_bytes()).unwrap(),
            HeaderValue::from_str(v).unwrap(),
        );
    }
    let redacted_headers = redact_sensitive_headers(&header_map);
    for k in [
        "authorization",
        "x-authorization",
        "x-auth-sign",
        "x-api-key",
    ] {
        assert_eq!(
            redacted_headers.get(k).map(String::as_str),
            Some(REDACTED_PLACEHOLDER),
            "expected HeaderMap header `{k}` to be redacted"
        );
    }
    assert_eq!(
        redacted_headers.get("content-type").map(String::as_str),
        Some("application/json")
    );
    assert_eq!(
        redacted_headers.get("x-request-id").map(String::as_str),
        Some("req-999")
    );
}

async fn collect_anthropic_sse(frames: Vec<Bytes>) -> String {
    let inner = futures_util::stream::iter(frames);
    let mut stream =
        OpenAIToAnthropicSseStream::new(inner, "msg_err_test".into(), "claude-3-5-sonnet".into());
    let mut out = String::new();
    while let Some(Ok(bytes)) = stream.next().await {
        out.push_str(std::str::from_utf8(&bytes).expect("valid utf-8 sse output"));
    }
    out
}

#[tokio::test]
async fn openai_to_anthropic_sse_propagates_explicit_and_bare_error_events() {
    let explicit_error = concat!(
        "event: error\n",
        "data: {\"type\":\"error\",\"error\":{\"type\":\"overloaded_error\",\"message\":\"upstream overloaded\"}}\n\n"
    );
    let out_explicit =
        collect_anthropic_sse(vec![Bytes::from_static(explicit_error.as_bytes())]).await;
    assert!(
        out_explicit.contains("event: error\n"),
        "got: {out_explicit}"
    );
    assert!(
        out_explicit.contains("upstream overloaded"),
        "got: {out_explicit}"
    );
    assert!(
        !out_explicit.contains("message_start"),
        "got: {out_explicit}"
    );
    assert!(!out_explicit.contains("end_turn"), "got: {out_explicit}");

    let bare_error = "data: {\"type\":\"error\",\"error\":{\"type\":\"rate_limit_error\",\"message\":\"slow down\"}}\n\n";
    let out_bare = collect_anthropic_sse(vec![Bytes::from_static(bare_error.as_bytes())]).await;
    assert!(out_bare.contains("event: error\n"), "got: {out_bare}");
    assert!(out_bare.contains("slow down"), "got: {out_bare}");
    assert!(!out_bare.contains("message_start"), "got: {out_bare}");
    assert!(!out_bare.contains("end_turn"), "got: {out_bare}");
}

fn split_utf8_chunks(s: &str, max_bytes: usize) -> Vec<&str> {
    let mut chunks = Vec::new();
    let mut start = 0;
    while start < s.len() {
        let mut end = (start + max_bytes).min(s.len());
        while end > start && !s.is_char_boundary(end) {
            end -= 1;
        }
        if end == start {
            // Single multibyte char wider than max_bytes: advance by one full char.
            let ch_len = s[start..].chars().next().map_or(1, char::len_utf8);
            end = start + ch_len;
        }
        chunks.push(&s[start..end]);
        start = end;
    }
    chunks
}

#[test]
fn inline_tool_stream_extractor_handles_nested_escaped_utf8_in_tiny_chunks() {
    let payload = r#"[TOOL_CALLS][{"name":"write_note","arguments":{"path":"/tmp/café.txt","nested":{"quote":"a \"quoted\" \\ path 🚀","tags":["α","β"]}}}]"#;

    for chunk_size in 1..=5 {
        let mut extractor = InlineToolStreamExtractor::new();
        let mut extracted_calls: Vec<Value> = Vec::new();

        for piece in split_utf8_chunks(payload, chunk_size) {
            let sse_chunk = json!({
                "id": "chatcmpl-1",
                "object": "chat.completion.chunk",
                "created": 1,
                "model": "mistral",
                "choices": [{
                    "index": 0,
                    "delta": { "content": piece },
                    "finish_reason": null
                }]
            })
            .to_string();

            if let StreamAction::Mutate(mutated) = extractor.process_chunk(&sse_chunk)
                && let Ok(val) = serde_json::from_str::<Value>(&mutated)
                && let Some(tcs) = val
                    .pointer("/choices/0/delta/tool_calls")
                    .and_then(Value::as_array)
            {
                extracted_calls.extend(tcs.iter().cloned());
            }
        }

        if let Some(final_payload) = extractor.finalize()
            && let Ok(val) = serde_json::from_str::<Value>(&final_payload)
            && let Some(tcs) = val
                .pointer("/choices/0/delta/tool_calls")
                .and_then(Value::as_array)
        {
            extracted_calls.extend(tcs.iter().cloned());
        }

        assert!(
            extractor.emitted_tool_call,
            "chunk_size={chunk_size}: expected emitted_tool_call=true"
        );
        assert_eq!(
            extracted_calls.len(),
            1,
            "chunk_size={chunk_size}: expected 1 tool call, got {extracted_calls:?}"
        );
        assert_eq!(
            extracted_calls[0]
                .pointer("/function/name")
                .and_then(Value::as_str),
            Some("write_note")
        );
        let raw_args = extracted_calls[0]
            .pointer("/function/arguments")
            .and_then(Value::as_str)
            .expect("arguments string");
        let parsed_args: Value = serde_json::from_str(raw_args).unwrap_or_else(|e| {
            panic!("chunk_size={chunk_size}: invalid args JSON `{raw_args}`: {e}")
        });
        assert_eq!(parsed_args["path"], "/tmp/café.txt");
        assert_eq!(parsed_args["nested"]["quote"], "a \"quoted\" \\ path 🚀");
        assert_eq!(parsed_args["nested"]["tags"], json!(["α", "β"]));
    }
}

#[test]
fn responses_sse_state_caps_tool_calls_at_128_and_drops_excess() {
    let mut state = ResponsesSseState::default();
    let mut accepted = 0usize;
    let mut dropped = 0usize;

    for i in 0..150usize {
        let line = format!(
            "data: {{\"type\":\"response.output_item.added\",\"item\":{{\"type\":\"function_call\",\"id\":\"item_{i}\",\"call_id\":\"call_{i}\",\"name\":\"tool_{i}\"}}}}"
        );
        let chunk = parse_responses_sse_stream_line(&line, "chatcmpl-r", 1, "gpt-5", &mut state)
            .expect("valid responses sse event");
        if chunk.is_some() {
            accepted += 1;
        } else {
            dropped += 1;
        }
    }

    assert_eq!(accepted, 128);
    assert_eq!(dropped, 22);
    assert_eq!(state.tool_calls.len(), 128);
}
