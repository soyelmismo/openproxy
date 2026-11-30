use super::*;

#[test]
fn test_embed_engine_adapter_config() {
    let adapter = EmbedEngineAdapter::new();
    assert_eq!(adapter.id().as_str(), "embeddinggemma");
    assert!(adapter.is_anonymous_fallback());
    assert_eq!(adapter.format(), AdapterFormat::Openai);
    assert_eq!(adapter.auth_type(), AdapterAuthType::None);
    assert_eq!(
        adapter.build_embeddings_url(&openproxy_types::ModelId::new("embeddinggemma")),
        "http://127.0.0.1:8787/v1/embeddings"
    );
}

#[tokio::test]
async fn test_embed_engine_fetch_models() {
    let adapter = EmbedEngineAdapter::new();
    let client = Arc::new(UpstreamClient::new());
    let models = adapter
        .fetch_models(&client, "")
        .await
        .expect("fetch_models should succeed");

    assert_eq!(models.len(), 2);
    assert_eq!(models[0].model_id.as_str(), "embeddinggemma");
    assert_eq!(models[1].model_id.as_str(), "embeddinggemma-doc");
    for model in &models {
        assert_eq!(model.target_format, TargetFormat::Openai);
        assert_eq!(model.model_type.as_deref(), Some("embedding"));
    }
}

#[test]
fn test_document_alias_is_distinguishable_from_query() {
    // dispatch_single_embedding routes on `contains("doc")`; guard the
    // contract the adapter's model list depends on.
    let adapter = EmbedEngineAdapter::new();
    assert!("embeddinggemma-doc".contains("doc"));
    assert!(!adapter.id().as_str().contains("doc"));
}
