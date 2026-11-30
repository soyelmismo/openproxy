//! Memory, 10k concurrency, layout, and zero-reallocation regression contracts.

use std::sync::Arc;
use std::time::Duration;

#[cfg(feature = "payments")]
use openproxy_core::api_key_quotas::QuotaCheck;
use openproxy_core::rate_limit::{
    InFlightLimiter, RateLimitConfig, RateLimitKey, RateLimiter, SlidingWindowRateLimiter,
};
use openproxy_core::unary::{MultipartFilePart, MultipartUpstreamPayload, build_multipart_body};
use openproxy_types::ids::ApiKeyId;

#[test]
fn multipart_build_body_exact_capacity_zero_realloc() {
    let boundary = "----OpenProxyFormBoundary0123456789abcdef";

    // Case 1: 1 file, injected model, no extra fields
    let file_a = [0x89u8, b'P', b'N', b'G', 1, 2, 3, 4];
    let body_single = build_multipart_body(
        boundary,
        "whisper-large-v3",
        MultipartUpstreamPayload {
            form_fields: &[],
            files: &[MultipartFilePart {
                field_name: "file",
                file_name: "clip.wav",
                content_type: "audio/wav",
                bytes: &file_a,
            }],
            inject_model_field: true,
        },
    );
    assert_eq!(
        body_single.len(),
        body_single.capacity(),
        "single-file multipart body must match exact precalculated capacity"
    );

    // Case 2: 3 files + multiple extra fields (inject_model_field = false)
    let file_b = vec![0xABu8; 257];
    let file_c = vec![0xCDu8; 1024];
    let fields = vec![
        ("model".to_string(), "gpt-image-1".to_string()),
        ("prompt".to_string(), "a crisp mountain sunrise".to_string()),
        ("size".to_string(), "1024x1024".to_string()),
        ("response_format".to_string(), "b64_json".to_string()),
    ];
    let files = [
        MultipartFilePart {
            field_name: "image[]",
            file_name: "frame_1.png",
            content_type: "image/png",
            bytes: &file_a,
        },
        MultipartFilePart {
            field_name: "image[]",
            file_name: "frame_2.png",
            content_type: "image/png",
            bytes: &file_b,
        },
        MultipartFilePart {
            field_name: "mask",
            file_name: "alpha_mask.png",
            content_type: "image/png",
            bytes: &file_c,
        },
    ];
    let body_multi = build_multipart_body(
        boundary,
        "gpt-image-1",
        MultipartUpstreamPayload {
            form_fields: &fields,
            files: &files,
            inject_model_field: false,
        },
    );
    assert_eq!(
        body_multi.len(),
        body_multi.capacity(),
        "multi-file multipart body must match exact precalculated capacity"
    );

    // Case 3: 3 files + multiple extra fields (inject_model_field = true overriding "model")
    let body_override = build_multipart_body(
        boundary,
        "upstream/override-model",
        MultipartUpstreamPayload {
            form_fields: &fields,
            files: &files,
            inject_model_field: true,
        },
    );
    assert_eq!(
        body_override.len(),
        body_override.capacity(),
        "model-override multipart body must match exact precalculated capacity"
    );
}

#[tokio::test]
async fn rate_limiters_10k_keys_bounded_and_inflight_releases() {
    // 1. SlidingWindowRateLimiter with 10,000 distinct keys under a bounded cap.
    let limiter = SlidingWindowRateLimiter::new(RateLimitConfig {
        max_requests: 5,
        window: Duration::from_secs(60),
        max_capacity: 2_000,
    });
    for i in 1..=10_000i64 {
        assert!(limiter.check(RateLimitKey::Key(ApiKeyId(i))));
    }
    limiter.cleanup();

    // 2. InFlightLimiter with 10,000 concurrent acquire/release operations.
    let inflight = Arc::new(InFlightLimiter::with_global_limit(10, 512));
    let mut join_set = tokio::task::JoinSet::new();
    for worker in 0..20i64 {
        let inflight = Arc::clone(&inflight);
        join_set.spawn(async move {
            for step in 0..500i64 {
                let key = RateLimitKey::Key(ApiKeyId(worker * 1_000 + step));
                let guard = inflight.try_acquire(key);
                assert!(guard.is_some(), "slot must be acquired for key {key:?}");
                if step % 50 == 0 {
                    tokio::task::yield_now().await;
                }
                drop(guard);
            }
        });
    }
    while let Some(res) = join_set.join_next().await {
        res.expect("worker task must not panic");
    }
    assert_eq!(
        inflight.global_active(),
        0,
        "global in-flight count must return to 0 after 10k acquire/release cycles"
    );
    assert_eq!(
        inflight.active(RateLimitKey::Key(ApiKeyId(0))),
        0,
        "per-key in-flight count must return to 0"
    );
}

#[cfg(feature = "payments")]
#[test]
fn quota_check_layout_size_guard() {
    assert!(
        std::mem::size_of::<QuotaCheck>() <= 24,
        "QuotaCheck grew beyond 24 bytes: got {}",
        std::mem::size_of::<QuotaCheck>()
    );
}

static SNAP_CONTRACT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn single_reader_pool(prefix: &str) -> (openproxy_db::testing::TempDir, openproxy_db::DbPool) {
    let dir = openproxy_db::testing::TempDir::new(prefix).expect("create temp dir");
    let db_path = dir.path().join("test.db");
    let pool = openproxy_db::DbPool::open_with_readers(&db_path, 1).expect("open 1-reader pool");
    {
        let mut conn = pool.writer();
        openproxy_db::migrations::run(&mut conn).expect("run migrations");
    }
    (dir, pool)
}

fn seed_routing_fixture(
    pool: &openproxy_db::DbPool,
    provider_id: &str,
    model_id: &str,
    combo_name: &str,
) -> (i64, i64) {
    let conn = pool.writer();
    openproxy_core::providers::create(
        &conn,
        openproxy_core::providers::NewProvider {
            id: &openproxy_types::ProviderId::new(provider_id),
            name: provider_id,
            base_url: "https://example.com",
            auth_type: openproxy_core::providers::AuthType::Bearer,
            format: openproxy_core::providers::ProviderFormat::Openai,
            extra_headers_json: None,
            auto_activate_keyword: None,
            rate_limit_scope: openproxy_types::RateLimitScope::Account,
        },
    )
    .expect("seed provider");
    conn.execute(
        "INSERT INTO accounts(provider_id, api_key_encrypted, health_status) VALUES (?1, X'00', 'healthy')",
        rusqlite::params![provider_id],
    )
    .expect("seed healthy account");
    conn.execute(
        "INSERT INTO models(provider_id, model_id, target_format) VALUES (?1, ?2, 'openai')",
        rusqlite::params![provider_id, model_id],
    )
    .expect("seed model");
    let model_row_id: i64 = conn
        .query_row(
            "SELECT id FROM models WHERE provider_id = ?1 AND model_id = ?2",
            rusqlite::params![provider_id, model_id],
            |r| r.get(0),
        )
        .expect("read model row id");
    let combo_id = openproxy_db::combos::create_combo(
        &conn,
        combo_name,
        openproxy_types::combos::Strategy::Priority,
        1,
    )
    .expect("create combo");
    conn.execute(
        "INSERT INTO combo_targets(combo_id, provider_id, model_row_id, priority_order) VALUES (?1, ?2, ?3, 0)",
        rusqlite::params![combo_id.0, provider_id, model_row_id],
    )
    .expect("insert combo target");
    let target_id: i64 = conn
        .query_row(
            "SELECT id FROM combo_targets WHERE combo_id = ?1 LIMIT 1",
            rusqlite::params![combo_id.0],
            |r| r.get(0),
        )
        .expect("read combo target id");
    (model_row_id, target_id)
}

#[test]
fn snapshot_lookup_model_by_row_id_no_deadlock_while_holding_reader() {
    let _guard = SNAP_CONTRACT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (_dir, pool) = single_reader_pool("openproxy-snap-nodl");
    let (model_row_id, _target_id) =
        seed_routing_fixture(&pool, "openrouter", "gpt-4o-mini", "nodl-combo");

    // Warm the decoupled RoutingSnapshot before resolving unary targets.
    let plan_fresh = openproxy_core::routing::snapshot::resolve_with_options_snap(
        &pool,
        "combo:nodl-combo",
        None,
        None,
    )
    .expect("warm snapshot");
    let plan_stale = openproxy_core::routing::snapshot::resolve_with_options_snap(
        &pool,
        "combo:nodl-combo",
        None,
        None,
    )
    .expect("second plan");

    let (tx, rx) = std::sync::mpsc::channel();
    let worker_pool = pool;
    std::thread::spawn(move || {
        // Fresh epoch: resolve_unary_targets holds the sole ReaderGuard while calling
        // routing::snapshot::lookup_model_by_row_id -> must hit cache without deadlocking.
        let targets_fresh = openproxy_core::unary::resolve_unary_targets(
            &worker_pool,
            plan_fresh,
            "combo:nodl-combo",
            openproxy_types::EndpointKind::Embedding,
            None,
            std::time::Instant::now(),
        )
        .expect("fresh resolve_unary_targets");
        assert_eq!(targets_fresh.len(), 1);
        assert_eq!(targets_fresh[0].upstream_model, "gpt-4o-mini");

        // Bump routing_config_epoch via a model metadata update so the cached snapshot
        // becomes stale. resolve_unary_targets again holds the sole ReaderGuard;
        // lookup_model_by_row_id must return None without calling pool.reader() and
        // cleanly fall back to models::get_by_row_id on the already-held reader.
        {
            let conn = worker_pool.writer();
            conn.execute(
                "UPDATE models SET display_name = 'stale-epoch-check' WHERE id = ?1",
                rusqlite::params![model_row_id],
            )
            .expect("bump config epoch via model update");
        }
        let targets_stale = openproxy_core::unary::resolve_unary_targets(
            &worker_pool,
            plan_stale,
            "combo:nodl-combo",
            openproxy_types::EndpointKind::Embedding,
            None,
            std::time::Instant::now(),
        )
        .expect("stale resolve_unary_targets");
        assert_eq!(targets_stale.len(), 1);
        assert_eq!(targets_stale[0].upstream_model, "gpt-4o-mini");
        let _ = tx.send(());
    });

    rx.recv_timeout(Duration::from_secs(5))
        .expect("resolve_unary_targets deadlocked on 1-reader DbPool");
}

#[test]
fn snapshot_cooldown_bump_preserves_catalog_without_full_rebuild() {
    let _guard = SNAP_CONTRACT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (_dir, pool) = single_reader_pool("openproxy-snap-cd");
    let (_model_row_id, target_id) =
        seed_routing_fixture(&pool, "openrouter", "m-cool-int", "cool-combo");

    // Warm catalog + cooldown overlay.
    let before = openproxy_core::routing::snapshot::resolve_with_options_snap(
        &pool,
        "combo:cool-combo",
        None,
        None,
    )
    .expect("initial snapshot resolve");
    let openproxy_core::routing::RoutingPlan::Combo {
        targets: before_targets,
        ..
    } = before
    else {
        panic!("expected combo plan before cooldown");
    };
    assert_eq!(before_targets.len(), 1, "target should be active initially");

    let config_epoch_before = openproxy_db::routing_config_epoch();
    let cooldown_epoch_before = openproxy_db::routing_cooldown_epoch();

    // Insert a cooldown row: bumps ONLY routing_cooldown_epoch, NOT routing_config_epoch.
    {
        let conn = pool.writer();
        conn.execute(
            "INSERT INTO target_cooldowns(combo_target_id, cooldown_until) VALUES (?1, '2999-01-01 00:00:00')",
            rusqlite::params![target_id],
        )
        .expect("insert cooldown");
    }
    assert!(
        openproxy_db::routing_cooldown_epoch() > cooldown_epoch_before,
        "target_cooldowns insert must advance routing_cooldown_epoch"
    );
    assert_eq!(
        openproxy_db::routing_config_epoch(),
        config_epoch_before,
        "target_cooldowns insert must not bump routing_config_epoch"
    );

    // Wait past the 50ms cooldown overlay debounce so the overlay refreshes.
    std::thread::sleep(Duration::from_millis(75));

    let after = openproxy_core::routing::snapshot::resolve_with_options_snap(
        &pool,
        "combo:cool-combo",
        None,
        None,
    )
    .expect("post-cooldown snapshot resolve");
    let openproxy_core::routing::RoutingPlan::Combo {
        targets: after_targets,
        ..
    } = after
    else {
        panic!("expected combo plan to remain resolvable from preserved catalog");
    };
    assert!(
        after_targets.is_empty(),
        "cooldown overlay refresh must filter out the cooled-down target"
    );

    // Direct model lookup must still resolve from the preserved catalog.
    let direct = openproxy_core::routing::snapshot::resolve_with_options_snap(
        &pool,
        "openrouter/m-cool-int",
        None,
        None,
    )
    .expect("direct model resolve after cooldown");
    assert!(
        matches!(direct, openproxy_core::routing::RoutingPlan::Combo { .. }),
        "catalog must remain intact after cooldown-only refresh"
    );
}
