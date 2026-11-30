use super::*;
use openproxy_adapters::adapters::{
    AdapterAuthType, AdapterFormat, CustomAdapter, ProviderAdapterConfig,
};

#[tokio::test]
async fn horde_job_id_validation_rejects_malformed_and_accepts_valid() {
    let server = httpmock::MockServer::start_async().await;
    let valid_id = "550e8400-e29b-41d4-a716-446655440000";
    let _check = server
        .mock_async(|when, then| {
            when.method(httpmock::Method::GET)
                .path(format!("/generate/check/{valid_id}"));
            then.status(200)
                .header("content-type", "application/json")
                .body(r#"{"done":true,"faulted":false}"#);
        })
        .await;
    let _status = server
        .mock_async(|when, then| {
            when.method(httpmock::Method::GET)
                .path(format!("/generate/status/{valid_id}"));
            then.status(200)
                .header("content-type", "application/json")
                .body(r#"{"done":true,"generations":[{"img":"AQID","model":"test"}]}"#);
        })
        .await;

    let adapter = ProviderAdapterEnum::Custom(Box::new(CustomAdapter::from_config(
        ProviderAdapterConfig {
            id: openproxy_types::ids::ProviderId::new("horde"),
            name: "AI Horde".into(),
            anonymous_fallback: true,
            rate_limit_scope: "account".into(),
            allow_loopback: true,
            predictive_rate_limit_enabled: false,
            base_url: server.base_url(),
            auth_type: AdapterAuthType::Bearer,
            format: AdapterFormat::Openai,
            extra_headers: vec![],
        },
    )));
    let client = UpstreamClient::new();

    let too_long = "a".repeat(129);
    for bad in ["../admin", "id?a=1", "id#x", "", too_long.as_str()] {
        let body = serde_json::json!({ "id": bad }).to_string();
        let err = poll_horde_image_generation(
            &client,
            &adapter,
            "0000000000",
            body.as_bytes(),
            HordePollContext {
                request_id: "req-1",
                trace_id: "req-1:1",
                started: Instant::now(),
                response_format: Some("b64_json"),
                has_alternatives: false,
            },
        )
        .await
        .expect_err(bad);
        assert!(
            matches!(err, CoreError::Validation(_)),
            "expected Validation error for job_id {bad:?}, got {err:?}"
        );
    }

    let valid_body = serde_json::json!({ "id": valid_id }).to_string();
    let res = poll_horde_image_generation(
        &client,
        &adapter,
        "0000000000",
        valid_body.as_bytes(),
        HordePollContext {
            request_id: "req-2",
            trace_id: "req-2:1",
            started: Instant::now(),
            response_format: Some("b64_json"),
            has_alternatives: false,
        },
    )
    .await
    .expect("valid UUID job_id should pass validation and complete");
    assert_eq!(res.data.len(), 1);
}
