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
                zdr: false,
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
            zdr: false,
        },
    )
    .await
    .expect("valid UUID job_id should pass validation and complete");
    assert_eq!(res.data.len(), 1);
}

#[test]
fn normalize_horde_base64_image_handles_webp_png_jpeg_and_invalid_inputs() {
    use base64::Engine as _;

    // 1. Real 1x1 WebP image is transcoded automatically to valid 1x1 PNG
    let mut webp_buf = std::io::Cursor::new(Vec::new());
    image::DynamicImage::new_rgba8(1, 1)
        .write_to(&mut webp_buf, image::ImageFormat::WebP)
        .expect("encode 1x1 webp");
    let webp_bytes = webp_buf.into_inner();
    assert!(is_webp_bytes(&webp_bytes));
    let webp_b64 = base64::engine::general_purpose::STANDARD.encode(&webp_bytes);
    let (clean_b64, mime, ext) =
        normalize_horde_base64_image(&webp_b64).expect("valid webp transcoded to png");
    assert_eq!((mime, ext), ("image/png", "png"));
    let decoded_png = base64::engine::general_purpose::STANDARD
        .decode(clean_b64.as_bytes())
        .expect("decode canonical png base64");
    assert!(decoded_png.starts_with(b"\x89PNG\r\n\x1a\n"));
    let parsed_png = image::load_from_memory_with_format(&decoded_png, image::ImageFormat::Png)
        .expect("re-decode transcoded png");
    assert_eq!((parsed_png.width(), parsed_png.height()), (1, 1));

    // Corrupt WebP with RIFF....WEBP header must fail cleanly instead of returning corrupt data
    let corrupt_webp_b64 =
        base64::engine::general_purpose::STANDARD.encode(b"RIFF\x24\x00\x00\x00WEBPcorrupt");
    assert!(
        normalize_horde_base64_image(&corrupt_webp_b64).is_err(),
        "corrupt WebP payload must return Err"
    );

    // 2. PNG with data URI prefix and embedded newlines/spaces
    let png_bytes = b"\x89PNG\r\n\x1a\nfake_png_body";
    let png_b64 = base64::engine::general_purpose::STANDARD.encode(png_bytes);
    let split_at = png_b64.len() / 2;
    let messy_png = format!(
        "  data:image/png;base64,{}\r\n  {}\n",
        &png_b64[..split_at],
        &png_b64[split_at..]
    );
    let (clean_png, mime_png, ext_png) =
        normalize_horde_base64_image(&messy_png).expect("valid data-uri png");
    assert_eq!((mime_png, ext_png), ("image/png", "png"));
    assert_eq!(clean_png, png_b64);

    // 3. Unpadded JPEG base64 (STANDARD_NO_PAD) -> normalized to STANDARD with padding
    let jpeg_bytes = [0xFFu8, 0xD8, 0xFF, 0xE0, 0x01];
    let jpeg_no_pad = base64::engine::general_purpose::STANDARD_NO_PAD.encode(jpeg_bytes);
    let jpeg_padded = base64::engine::general_purpose::STANDARD.encode(jpeg_bytes);
    assert_ne!(jpeg_no_pad, jpeg_padded);
    let (clean_jpeg, mime_jpeg, ext_jpeg) =
        normalize_horde_base64_image(&jpeg_no_pad).expect("unpadded jpeg base64");
    assert_eq!((mime_jpeg, ext_jpeg), ("image/jpeg", "jpeg"));
    assert_eq!(clean_jpeg, jpeg_padded);

    // 4. Empty or invalid base64 -> Err
    for bad in [
        "",
        "   ",
        "not!valid!base64@@@",
        "data:image/png,no_base64_marker",
    ] {
        assert!(
            normalize_horde_base64_image(bad).is_err(),
            "expected error for malformed input: {bad:?}"
        );
    }
}
