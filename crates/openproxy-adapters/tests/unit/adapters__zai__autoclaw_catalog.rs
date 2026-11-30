use super::*;

#[cfg(feature = "upstream-hyper")]
#[tokio::test]
async fn autoclaw_catalog_refresh_updates_cache_and_keeps_last_good_on_http_error() {
    use crate::upstream::tests_helper::build_mock_upstream_routing;
    let upstream = build_mock_upstream_routing(|path| {
        assert_eq!(path, "/autoclaw-proxy/proxy/autoclaw-model-config");
        (200, r#"{"models":["zaicoding_glm-5.3","zai_glm-5.3-flash",{"id":"zai_glm-x-preview","name":"GLM-5.4"},{"id":"zai_test_dynamic","name":"GLM-Test-Dynamic","api":"anthropic-messages"}]}"#.into())
    }).await;
    let original = CATALOG.read().unwrap().clone();
    let models = discover(&upstream, "fixture-token").await.unwrap();
    let selected = find_managed_model("glm-test-dynamic").unwrap();
    let new_preview = find_managed_model("glm-5.4").unwrap();
    let unavailable =
        crate::upstream::tests_helper::build_mock_upstream_returning_status(401, "{}").await;
    let failed_refresh = discover(&unavailable, "fixture-token").await;
    let retained = find_managed_model("GLM-Test-Dynamic");
    *CATALOG.write().unwrap() = original;
    assert!(
        models
            .iter()
            .any(|m| m.model_id.as_str() == "GLM-Test-Dynamic")
    );
    assert_eq!(selected.upstream_id, "zai_test_dynamic");
    assert_eq!(selected.model.target_format, TargetFormat::Anthropic);
    assert_eq!(new_preview.upstream_id, "zai_glm-x-preview");
    assert_eq!(new_preview.model.target_format, TargetFormat::Openai);
    assert!(failed_refresh.is_err());
    assert!(retained.is_some());
}

#[test]
fn autoclaw_catalog_keeps_exact_wire_ids_and_new_variants() {
    let models = parse_catalog(
        br#"{"models":[
        {"id":"zaicoding_glm-5.3","name":"GLM-5.3"},
        {"id":"zai_glm-5.3-flash","name":"GLM-5.3-Flash"},
        {"id":"zai_glm-5.3-flashx-legal","name":"GLM-5.3-FlashX-Legal"},
        {"id":"zai_glm-x-preview","name":"GLM-5.4","contextWindow":1048576,
         "maxTokens":307200,"reasoning":true,"input":["image","text"]},
        {"id":"zai_new","name":"Next model","api":"anthropic-messages"}
    ]}"#,
    )
    .unwrap();
    let pairs: Vec<_> = models
        .iter()
        .map(|m| (m.model.model_id.as_str(), m.upstream_id.as_str()))
        .collect();
    assert_eq!(
        pairs,
        [
            ("GLM-5.3", "zaicoding_glm-5.3"),
            ("GLM-5.3-Flash", "zai_glm-5.3-flash"),
            ("GLM-5.3-FlashX-Legal", "zai_glm-5.3-flashx-legal"),
            ("GLM-5.4", "zai_glm-x-preview"),
            ("zai_new", "zai_new")
        ]
    );
    assert_eq!(models[3].model.max_output_tokens, Some(307200));
    assert_eq!(
        models[3].model.capabilities.as_ref().unwrap().vision,
        Some(true)
    );
    assert_eq!(models[4].model.target_format, TargetFormat::Anthropic);
}

#[test]
fn autoclaw_catalog_rejects_empty_malformed_or_ambiguous_updates() {
    for body in [
        r#"{"models":[]}"#,
        r#"{"data":[]}"#,
        r#"{"models":[{"id":"x","api":"other"}]}"#,
        r#"{"models":[{"id":"x","name":"GLM-5.4"},{"id":"y","name":"glm-5.4"}]}"#,
    ] {
        assert!(parse_catalog(body.as_bytes()).is_err());
    }
}

#[test]
fn autoclaw_catalog_only_invalidates_wallet_snapshots_for_new_models() {
    let mut first = parse_catalog(br#"{"models":["zaicoding_glm-5.3", "first"]}"#).unwrap();
    stamp_discovery(&mut first, None, 100);
    let mut next =
        parse_catalog(br#"{"models":["zaicoding_glm-5.3", "first", "second"]}"#).unwrap();
    stamp_discovery(&mut next, Some(&first), 200);
    assert_eq!(
        next.iter().map(|m| m.discovered_at).collect::<Vec<_>>(),
        [0, 100, 200]
    );
}
