use super::*;
use openproxy_types::{OpenAIMessage, OpenAIRequestView};
use serde_json::json;

#[test]
fn test_normalize_openai_request() {
    let adapter = CloudflareWorkersAIAdapter::new();
    let mut extra_map = serde_json::Map::new();
    extra_map.insert("extra_null".to_string(), serde_json::Value::Null);
    extra_map.insert("extra_valid".to_string(), json!(1));

    let stop = None;
    let tool_choice = None;
    let user = None;

    let mut view = OpenAIRequestView {
        model: "test-model",
        messages: std::borrow::Cow::Owned(vec![OpenAIMessage {
            role: "user".into(),
            content: Some(json!([{"type": "text", "text": "hello"}])),
            name: None,
            tool_call_id: None,
            tool_calls: None,
            extra: serde_json::Map::default(),
        }]),
        temperature: Some(0.7),
        max_tokens: None,
        top_p: None,
        stop: &stop,
        tools: None,
        tool_choice: &tool_choice,
        top_k: None,
        user: &user,
        extra: std::borrow::Cow::Owned(extra_map),
        stream: false,
    };

    adapter.normalize_openai_request(&mut view);

    assert_eq!(view.temperature, None);
    assert!(!view.extra.contains_key("extra_null"));
    assert!(view.extra.contains_key("extra_valid"));
    assert_eq!(view.messages[0].content, Some(json!("hello")));
}

#[test]
fn test_cloudflare_urls_for_account() {
    let adapter = CloudflareWorkersAIAdapter::new();
    let model = ModelId::new("test-model");

    // Normal label
    let chat_url = adapter.build_chat_url_for_account(TargetFormat::Openai, &model, "my-account");
    assert_eq!(
        chat_url,
        "https://api.cloudflare.com/client/v4/accounts/my-account/ai/v1/chat/completions"
    );

    let models_url = adapter.models_url_for_account("my-account").unwrap();
    assert_eq!(
        models_url,
        "https://api.cloudflare.com/client/v4/accounts/my-account/ai/models/search"
    );

    // Label with slashes
    let chat_url_slashes =
        adapter.build_chat_url_for_account(TargetFormat::Openai, &model, "my/account");
    assert_eq!(
        chat_url_slashes,
        "https://api.cloudflare.com/client/v4/accounts/myaccount/ai/v1/chat/completions"
    );

    let models_url_slashes = adapter.models_url_for_account("my/account").unwrap();
    assert_eq!(
        models_url_slashes,
        "https://api.cloudflare.com/client/v4/accounts/myaccount/ai/models/search"
    );

    // Label with dots
    let chat_url_dots =
        adapter.build_chat_url_for_account(TargetFormat::Openai, &model, "../account");
    assert_eq!(
        chat_url_dots,
        "https://api.cloudflare.com/client/v4/accounts/account/ai/v1/chat/completions"
    );

    let models_url_dots = adapter.models_url_for_account("../account").unwrap();
    assert_eq!(
        models_url_dots,
        "https://api.cloudflare.com/client/v4/accounts/account/ai/models/search"
    );

    // Empty label
    assert_eq!(adapter.models_url_for_account(""), None);
    assert_eq!(adapter.models_url_for_account("   "), None);
}

#[test]
fn test_cloudflare_build_chat_url_and_disabled_extra_fields() {
    let adapter = CloudflareWorkersAIAdapter::new();
    let model = ModelId::new("test-model");

    let label_less_url = adapter.build_chat_url(TargetFormat::Openai, &model);
    assert!(label_less_url.contains("MISSING_ACCOUNT_LABEL_USE_build_chat_url_for_account"));

    let mut extra_map = serde_json::Map::new();
    extra_map.insert("disabled".to_string(), json!(true));
    extra_map.insert("other".to_string(), json!("value"));

    let stop = None;
    let tool_choice = None;
    let user = None;

    let mut view = OpenAIRequestView {
        model: "test-model",
        messages: std::borrow::Cow::Owned(vec![]),
        temperature: Some(0.5),
        max_tokens: None,
        top_p: None,
        stop: &stop,
        tools: None,
        tool_choice: &tool_choice,
        top_k: None,
        user: &user,
        extra: std::borrow::Cow::Owned(extra_map),
        stream: false,
    };

    adapter.normalize_openai_request(&mut view);
    assert!(!view.extra.contains_key("disabled"));
    assert!(view.extra.contains_key("other"));
}

#[tokio::test]
async fn test_fetch_models_for_account_empty_label_validation_error() {
    let adapter = CloudflareWorkersAIAdapter::new();
    let client = Arc::new(UpstreamClient::new());

    let err = adapter
        .fetch_models_for_account(&client, "api-key", "   ")
        .await
        .expect_err("should fail with validation error for empty label");

    match err {
        CoreError::Validation(msg) => {
            assert!(msg.contains("account label is empty"));
        }
        _ => panic!("Expected CoreError::Validation, got {err:?}"),
    }
}

#[tokio::test]
async fn test_fetch_models_for_account_rejects_traversal_only_label() {
    let adapter = CloudflareWorkersAIAdapter::new();
    assert_eq!(adapter.models_url_for_account("../.."), None);

    let client = Arc::new(UpstreamClient::new());
    let err = adapter
        .fetch_models_for_account(&client, "api-key", "../..")
        .await
        .expect_err("traversal-only label must fail validation");
    assert!(matches!(err, CoreError::Validation(_)));
}
