use super::*;
use crate::images::png_mask::{paeth_predictor, png_crc32_chunk, write_png_chunk};
use openproxy_db as core_db;
use openproxy_types::CoreError;
use openproxy_types::ids::{ProviderId, RequestId};
use std::path::PathBuf;

fn fresh_pool() -> (core_db::DbPool, PathBuf) {
    let pool = core_db::DbPool::test_pool_with_prefix("openproxy-image-test").expect("open pool");
    let path = pool.path().to_path_buf();
    (pool, path)
}

#[test]
fn test_resolve_image_targets_not_found() {
    let (pool, _dir) = fresh_pool();
    let plan = RoutingPlan::NotFound {
        model: "nonexistent-model".into(),
        hint: None,
    };
    let res = resolve_image_targets(&pool, plan, "nonexistent-model", None, Instant::now());
    assert!(matches!(res, Err(CoreError::ModelNotFound { .. })));
}

#[test]
fn test_record_image_usage_row() {
    let (pool, _dir) = fresh_pool();
    let provider = ProviderId::new("openai");
    record_unary_usage(
        &pool,
        &UnaryUsageArgs {
            request_id: RequestId::new(),
            attempt_meta: None,
            api_key_id: None,
            provider_id: &provider,
            account_id: None,
            combo_id: None,
            combo_target_id: None,
            model_row_id: None,
            upstream_model_id: "dall-e-3",
            prompt_tokens: None,
            completion_tokens: None,
            status_code: 200,
            error_msg: None,
            total_ms: 120,
            endpoint_kind: EndpointKind::Image,
            request_body_json: None,
            response_body_json: None,
            audio_ms: None,
        },
    );

    let r = pool.reader();
    let count: i64 = r
        .query_row(
            "SELECT COUNT(*) FROM usage WHERE endpoint_kind = 'image'",
            [],
            |row| row.get(0),
        )
        .expect("query usage");
    assert_eq!(count, 1);
}

#[tokio::test(flavor = "current_thread")]
async fn async_usage_waits_for_writer_without_blocking_tokio() {
    let (pool, _dir) = fresh_pool();
    let writer = pool.writer_arc();
    let (locked_tx, locked_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let blocker = std::thread::spawn(move || {
        let _guard = writer.lock();
        locked_tx.send(()).unwrap();
        release_rx.recv().unwrap();
    });
    locked_rx.await.unwrap();
    let provider = ProviderId::new("openai");
    let args = UnaryUsageArgs {
        request_id: RequestId::new(),
        attempt_meta: None,
        api_key_id: None,
        provider_id: &provider,
        account_id: None,
        combo_id: None,
        combo_target_id: None,
        model_row_id: None,
        upstream_model_id: "dall-e-3",
        prompt_tokens: None,
        completion_tokens: None,
        status_code: 200,
        error_msg: None,
        total_ms: 120,
        endpoint_kind: EndpointKind::Image,
        request_body_json: None,
        response_body_json: None,
        audio_ms: None,
    };
    let record = crate::unary::record_unary_usage_async(&pool, &args);
    tokio::pin!(record);
    let pending = tokio::time::timeout(std::time::Duration::from_millis(150), &mut record).await;
    release_tx.send(()).unwrap();
    assert!(pending.is_err());
    record
        .await
        .expect("usage row is recorded once the writer is free");
    blocker.join().unwrap();
    let count = pool
        .spawn_read(|conn| {
            conn.query_row("SELECT count(*) FROM usage", [], |row| row.get::<_, i64>(0))
                .map_err(core_db::error::map_db_error)
        })
        .await
        .unwrap();
    assert_eq!(count, 1);
}

#[tokio::test]
async fn async_not_found_resolution_records_usage_before_returning() {
    let (pool, _dir) = fresh_pool();
    let plan = RoutingPlan::NotFound {
        model: "missing".into(),
        hint: Some("check models".into()),
    };
    let result = resolve_image_targets_async(&pool, plan, "missing", None, Instant::now()).await;
    let Err(CoreError::ModelNotFound { model, .. }) = result else {
        panic!("expected model not found");
    };
    assert!(model.contains("check models"));
    let count = pool
        .spawn_read(|conn| {
            conn.query_row(
                "SELECT count(*) FROM usage WHERE status_code = 404 AND endpoint_kind = 'image'",
                [],
                |row| row.get::<_, i64>(0),
            )
            .map_err(core_db::error::map_db_error)
        })
        .await
        .unwrap();
    assert_eq!(count, 1);
}

#[test]
fn test_paeth_predictor() {
    assert_eq!(paeth_predictor(10, 10, 10), 10);
    assert_eq!(paeth_predictor(50, 100, 20), 100);
    assert_eq!(paeth_predictor(100, 50, 20), 100);
}

#[test]
fn test_png_crc32() {
    // CRC32 of chunk b"IEND" with empty data
    let crc = png_crc32_chunk(*b"IEND", &[]);
    assert_eq!(crc, 0xAE42_6082);
}

fn create_test_rgba_png(width: u32, height: u32, pixels: &[[u8; 4]]) -> Vec<u8> {
    let mut raw_scanlines = Vec::new();
    for y in 0..height as usize {
        raw_scanlines.push(0u8); // filter 0
        for x in 0..width as usize {
            raw_scanlines.extend_from_slice(&pixels[y * width as usize + x]);
        }
    }
    let compressed = miniz_oxide::deflate::compress_to_vec_zlib(&raw_scanlines, 6);
    let mut out = Vec::new();
    out.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.push(8);
    ihdr.push(6); // RGBA
    ihdr.push(0);
    ihdr.push(0);
    ihdr.push(0);
    write_png_chunk(&mut out, *b"IHDR", &ihdr);
    write_png_chunk(&mut out, *b"IDAT", &compressed);
    write_png_chunk(&mut out, *b"IEND", &[]);
    out
}

#[test]
fn test_extract_png_alpha_mask_with_transparency() {
    // 2x2 image: top-left has alpha=0 (transparent), others have alpha=255 (opaque)
    let pixels = [
        [255, 0, 0, 0],     // transparent
        [0, 255, 0, 255],   // opaque
        [0, 0, 255, 255],   // opaque
        [255, 255, 0, 255], // opaque
    ];
    let png = create_test_rgba_png(2, 2, &pixels);
    let mask = extract_png_alpha_mask(&png);
    assert!(mask.is_some(), "expected mask to be extracted");

    let mask_bytes = mask.unwrap();
    assert!(mask_bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]));
}

#[test]
fn test_extract_png_alpha_mask_opaque_returns_none() {
    // 2x2 image with no transparent pixels
    let pixels = [
        [255, 0, 0, 255],
        [0, 255, 0, 255],
        [0, 0, 255, 255],
        [255, 255, 0, 255],
    ];
    let png = create_test_rgba_png(2, 2, &pixels);
    let mask = extract_png_alpha_mask(&png);
    assert!(mask.is_none(), "opaque image should return None");
}

#[test]
fn test_extract_png_alpha_mask_invalid_input() {
    assert!(extract_png_alpha_mask(b"").is_none());
    assert!(extract_png_alpha_mask(b"not a png image").is_none());
}

#[test]
fn test_consolidate_image_targets_merges_horde_same_account() {
    let targets = vec![
        ImageTargets {
            provider: ProviderId::new("horde"),
            account_id: None,
            model_row_id: None,
            combo_target_id: None,
            upstream_model: "AlbedoBase XL 3.1".to_string(),
            combo_id: None,
        },
        ImageTargets {
            provider: ProviderId::new("horde"),
            account_id: None,
            model_row_id: None,
            combo_target_id: None,
            upstream_model: "SDXL 1.0".to_string(),
            combo_id: None,
        },
        ImageTargets {
            provider: ProviderId::new("horde"),
            account_id: None,
            model_row_id: None,
            combo_target_id: None,
            upstream_model: "AlbedoBase XL 3.1".to_string(), // duplicate model
            combo_id: None,
        },
        ImageTargets {
            provider: ProviderId::new("openai"),
            account_id: None,
            model_row_id: None,
            combo_target_id: None,
            upstream_model: "dall-e-3".to_string(),
            combo_id: None,
        },
    ];

    let consolidated = consolidate_image_targets(targets);
    assert_eq!(consolidated.len(), 2);
    assert_eq!(consolidated[0].provider.as_str(), "horde");
    assert_eq!(consolidated[0].upstream_model, "AlbedoBase XL 3.1,SDXL 1.0");
    assert_eq!(consolidated[1].provider.as_str(), "openai");
    assert_eq!(consolidated[1].upstream_model, "dall-e-3");
}

#[test]
fn test_dispatch_horde_img2img_selects_image_array_before_mask() {
    let body = crate::images::multipart::ParsedImageMultipartBody {
        model_name: "SDXL 1.0".into(),
        files: vec![
            crate::images::multipart::MultipartFile {
                name: "mask".into(),
                file_name: "mask.png".into(),
                content_type: "image/png".into(),
                bytes: bytes::Bytes::from_static(b"mask-bytes"),
            },
            crate::images::multipart::MultipartFile {
                name: "image[]".into(),
                file_name: "source.png".into(),
                content_type: "image/png".into(),
                bytes: bytes::Bytes::from_static(b"source-bytes"),
            },
        ],
        form_fields: vec![("prompt".into(), "edit".into())],
    };

    let selected = crate::images::multipart_exec::select_horde_source_image(&body)
        .expect("should select source image");
    assert_eq!(selected.name, "image[]");
    assert_eq!(&selected.bytes[..], b"source-bytes");
}

#[test]
fn test_effective_horde_model_merges_same_account_and_skips_others() {
    use crate::images::shared::effective_horde_model;
    use openproxy_types::ids::AccountId;

    let targets = vec![
        ImageTargets {
            provider: ProviderId::new("horde"),
            account_id: Some(AccountId(1)),
            model_row_id: None,
            combo_target_id: None,
            upstream_model: "SDXL".into(),
            combo_id: None,
        },
        ImageTargets {
            provider: ProviderId::new("horde"),
            account_id: Some(AccountId(1)),
            model_row_id: None,
            combo_target_id: None,
            upstream_model: "Flux".into(),
            combo_id: None,
        },
        ImageTargets {
            provider: ProviderId::new("horde"),
            account_id: Some(AccountId(2)),
            model_row_id: None,
            combo_target_id: None,
            upstream_model: "OtherAcc".into(),
            combo_id: None,
        },
        ImageTargets {
            provider: ProviderId::new("openai"),
            account_id: Some(AccountId(1)),
            model_row_id: None,
            combo_target_id: None,
            upstream_model: "dall-e-3".into(),
            combo_id: None,
        },
    ];

    assert_eq!(effective_horde_model(&targets, &targets[0]), "SDXL,Flux");
    assert_eq!(effective_horde_model(&targets, &targets[2]), "OtherAcc");
    assert_eq!(effective_horde_model(&targets, &targets[3]), "dall-e-3");
}

#[tokio::test]
async fn test_collect_and_parse_image_response_handles_200_4xx_and_invalid_json() {
    use crate::images::shared::{
        HordePollArgs, ImageAttemptContext, collect_and_parse_image_response,
    };
    use axum::Router;
    use axum::http::StatusCode;
    use axum::routing::get;
    use openproxy_adapters::adapters::ProviderAdapterEnum;
    use openproxy_adapters::upstream::{
        CancellationToken, TimeoutProfile, UpstreamClient, UpstreamRequest,
    };
    use openproxy_pipeline::circuit_breaker::{CircuitBreakerKey, CircuitBreakerRegistry, Health};
    use openproxy_types::ids::{AccountId, RequestId};
    use std::sync::Arc;
    use tokio::net::TcpListener;

    let app = Router::new()
        .route(
            "/ok",
            get(|| async {
                (
                    StatusCode::OK,
                    r#"{"created":1700000000,"data":[{"url":"https://img.test/1.png"}]}"#,
                )
            }),
        )
        .route(
            "/err400",
            get(|| async { (StatusCode::BAD_REQUEST, "bad prompt") }),
        )
        .route("/badjson", get(|| async { (StatusCode::OK, "{not-json") }));

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = UpstreamClient::new();
    let adapter = ProviderAdapterEnum::from_provider_id("openrouter").expect("openrouter adapter");
    let target = ImageTargets {
        provider: ProviderId::new("openai"),
        account_id: Some(AccountId(42)),
        model_row_id: None,
        combo_target_id: None,
        upstream_model: "dall-e-3".into(),
        combo_id: None,
    };

    let fetch = |path: &str| {
        let client = Arc::clone(&client);
        let url = format!("http://{addr}{path}");
        async move {
            let mut req = UpstreamRequest::get(url);
            req.allow_loopback = true;
            client
                .call(req, TimeoutProfile::Chat, CancellationToken::new())
                .await
                .expect("http call")
        }
    };

    // 1. 400 error records circuit-breaker failure and maps to Validation
    let cb_cfg = openproxy_types::config::CircuitBreakerConfig {
        failure_threshold: 1,
        unhealthy_duration_ms: 60_000,
    };
    let cb = CircuitBreakerRegistry::new(&cb_cfg);
    let ctx = ImageAttemptContext {
        request_id: RequestId::new(),
        trace_id: "trace-400",
        started: Instant::now(),
        target: &target,
        circuit_breaker: &cb,
        log_prefix: "Image target",
        horde_err_prefix: "horde generation",
        zdr: false,
    };
    let horde = HordePollArgs {
        upstream_client: &client,
        adapter: &adapter,
        api_key: "sk-test",
        response_format: None,
        has_alternatives: false,
    };
    let err = collect_and_parse_image_response(fetch("/err400").await, &ctx, horde)
        .await
        .expect_err("400 must fail");
    assert!(matches!(err, CoreError::Validation(_)), "got {err:?}");
    assert_eq!(
        cb.is_healthy(CircuitBreakerKey::Account(AccountId(42))),
        Health::Unhealthy
    );

    // 2. Invalid JSON maps to CoreError::Parse
    let cb2 = CircuitBreakerRegistry::new(&cb_cfg);
    let ctx2 = ImageAttemptContext {
        circuit_breaker: &cb2,
        ..ctx
    };
    let horde2 = HordePollArgs {
        upstream_client: &client,
        adapter: &adapter,
        api_key: "sk-test",
        response_format: None,
        has_alternatives: false,
    };
    let parse_err = collect_and_parse_image_response(fetch("/badjson").await, &ctx2, horde2)
        .await
        .expect_err("invalid json must fail");
    assert!(
        matches!(parse_err, CoreError::Parse(_)),
        "got {parse_err:?}"
    );

    // 3. 200 OK parses cleanly and records circuit-breaker success
    let horde3 = HordePollArgs {
        upstream_client: &client,
        adapter: &adapter,
        api_key: "sk-test",
        response_format: None,
        has_alternatives: false,
    };
    let (parsed, status) = collect_and_parse_image_response(fetch("/ok").await, &ctx2, horde3)
        .await
        .expect("200 must succeed");
    assert_eq!(status, 200);
    assert_eq!(parsed.data.len(), 1);
    assert_eq!(
        cb2.is_healthy(CircuitBreakerKey::Account(AccountId(42))),
        Health::Healthy
    );
}

#[tokio::test]
async fn test_settle_image_usage_records_max_delivered_images_when_usage_absent() {
    use crate::images::shared::{SettleImageUsageArgs, settle_image_usage};
    use crate::unary::UnaryCreditLease;
    use openproxy_types::ids::RequestId;
    use openproxy_types::{ImageData, ImageGenerationResponse};

    let (pool, _dir) = fresh_pool();
    let target = ImageTargets {
        provider: ProviderId::new("openai"),
        account_id: None,
        model_row_id: None,
        combo_target_id: None,
        upstream_model: "dall-e-3".into(),
        combo_id: None,
    };
    let resp = ImageGenerationResponse {
        created: 1_700_000_000,
        data: vec![
            ImageData {
                url: Some("https://img.test/1.png".into()),
                b64_json: None,
                revised_prompt: None,
            },
            ImageData {
                url: Some("https://img.test/2.png".into()),
                b64_json: None,
                revised_prompt: None,
            },
            ImageData {
                url: Some("https://img.test/3.png".into()),
                b64_json: None,
                revised_prompt: None,
            },
        ]
        .into_boxed_slice(),
        usage: None,
        background: None,
        output_format: None,
        quality: None,
        size: None,
    };

    let mut credit = UnaryCreditLease::admit(&pool, None)
        .await
        .expect("free key admit");
    settle_image_usage(
        &mut credit,
        &pool,
        &resp,
        SettleImageUsageArgs {
            request_id: RequestId::new(),
            api_key_id: None,
            target: &target,
            status_code: 200,
            total_ms: 55,
            requested_images: Some(2),
            request_body_json: None,
            response_body_json: None,
            bound: None,
        },
    )
    .await
    .expect("settle");

    let r = pool.reader();
    let prompt_tokens: i64 = r
        .query_row(
            "SELECT prompt_tokens FROM usage WHERE endpoint_kind = 'image' ORDER BY id DESC LIMIT 1",
            [],
            |row| row.get(0),
        )
        .expect("usage row");
    assert_eq!(
        prompt_tokens, 3,
        "max(requested=2, actual=3) must be recorded"
    );
}
