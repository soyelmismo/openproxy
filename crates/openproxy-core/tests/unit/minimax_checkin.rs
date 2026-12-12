use super::{
    INFLIGHT_LOCKS, PersistCheckinInput, account_inflight_lock, clear_failure_cooldown,
    default_region_for_provider, failure_cooldown_remaining_at, is_minimax_provider,
    persist_minimax_checkin, record_failure_cooldown_at, resolve_display_label,
    run_account_checkin_with_proxy, run_periodic_checkin_scheduler,
};
use crate::error::CoreError;
use crate::ids::AccountId;
use crate::oauth::OAuthProviderRegistry;
use crate::oauth::minimax::MiniMaxAccountMeta;
use crate::oauth::minimax::checkin::DailyCheckinSummary;
use crate::oauth::minimax::identity::MiniMaxIdentity;
use crate::oauth::minimax::matrix::MiniMaxRegion;
use openproxy_adapters::upstream::UpstreamClient;
use openproxy_db::DbPool;
use openproxy_db::secrets::MasterKey;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

fn minimax_pool() -> (Arc<DbPool>, AccountId, Arc<MasterKey>) {
    let pool = DbPool::test_pool_with_prefix("openproxy-minimax-checkin-test").expect("open pool");
    let master_key = Arc::new(MasterKey::generate().expect("master key"));
    let aid = AccountId(1);
    {
        let conn = pool.open_connection().expect("open conn");
        conn.execute(
            "INSERT INTO providers(id, name, base_url, auth_type, format) \
             VALUES ('minimax', 'MiniMax', 'https://agent.minimax.io', 'oauth', 'anthropic')",
            [],
        )
        .expect("seed provider");
        conn.execute(
            "INSERT INTO accounts(provider_id, auth_type, label) VALUES ('minimax', 'oauth', '')",
            [],
        )
        .expect("seed account");
        let enc_tok = master_key.encrypt("opaque-non-jwt-token").expect("encrypt");
        conn.execute(
            "UPDATE accounts SET access_token_encrypted = ?1 WHERE id = ?2",
            rusqlite::params![enc_tok, aid.0],
        )
        .expect("seed token");
    }
    (Arc::new(pool), aid, master_key)
}

fn read_specific(pool: &DbPool, aid: AccountId, master_key: &MasterKey) -> Option<String> {
    let conn = pool.open_connection().expect("open conn");
    let raw: Option<String> = conn
        .query_row(
            "SELECT oauth_provider_specific FROM accounts WHERE id = ?1",
            rusqlite::params![aid.0],
            |r| r.get(0),
        )
        .ok()
        .flatten();
    raw.map(|b64| {
        openproxy_db::accounts::decrypt_oauth_provider_specific(Some(&b64), master_key)
            .expect("decrypt provider specific")
    })
}

fn write_specific(pool: &DbPool, aid: AccountId, master_key: &MasterKey, json: &str) {
    let conn = pool.open_connection().expect("open conn");
    let enc = openproxy_db::accounts::encrypt_oauth_provider_specific(json, master_key)
        .expect("encrypt provider specific");
    conn.execute(
        "UPDATE accounts SET oauth_provider_specific = ?1 WHERE id = ?2",
        rusqlite::params![enc, aid.0],
    )
    .expect("seed provider specific");
}

#[tokio::test]
async fn periodic_checkin_scheduler_runs_cycle_and_cancels_during_interval_sleep() {
    let cancel = CancellationToken::new();
    let runs = Arc::new(AtomicUsize::new(0));
    let runs_clone = Arc::clone(&runs);
    let cancel_clone = cancel.clone();

    run_periodic_checkin_scheduler("TestCheckin", 0, 3_600, cancel, move |_c| {
        let runs = Arc::clone(&runs_clone);
        let cancel_trigger = cancel_clone.clone();
        async move {
            runs.fetch_add(1, Ordering::SeqCst);
            // Cancel so the post-cycle sleep(3600s) exits immediately.
            cancel_trigger.cancel();
        }
    })
    .await;

    assert_eq!(
        runs.load(Ordering::SeqCst),
        1,
        "scheduler must run cycle_fn once and exit cooperatively during interval sleep"
    );
}

#[test]
fn is_minimax_provider_matches_all_aliases() {
    for id in ["minimax", "minimax-coding", "minimax-managed", "minimax-cn"] {
        assert!(is_minimax_provider(id), "expected {id} to match");
    }
    assert!(!is_minimax_provider("zai"));
    assert!(!is_minimax_provider("codex"));
}

#[test]
fn default_region_derives_from_provider_id() {
    assert_eq!(
        default_region_for_provider("minimax-cn"),
        MiniMaxRegion::China
    );
    assert_eq!(
        default_region_for_provider("minimax"),
        MiniMaxRegion::Global
    );
    assert_eq!(
        default_region_for_provider("minimax-coding"),
        MiniMaxRegion::Global
    );
}

#[test]
fn resolve_display_label_prioritizes_email_then_non_generic_name() {
    let id_with_name = MiniMaxIdentity {
        real_user_id: Some("999".into()),
        email: None,
        display_name: Some("Alice".into()),
    };
    assert_eq!(
        resolve_display_label(Some("alice@example.com"), &id_with_name, "999"),
        "alice@example.com"
    );
    assert_eq!(resolve_display_label(None, &id_with_name, "999"), "Alice");

    let id_generic = MiniMaxIdentity {
        real_user_id: Some("999".into()),
        email: None,
        display_name: Some("MiniMax User".into()),
    };
    assert_eq!(
        resolve_display_label(Some(" "), &id_generic, "999"),
        "MiniMax User 999"
    );
}

#[test]
fn persist_minimax_checkin_merges_fields_and_respects_claimed_today() {
    let (pool, aid, mk) = minimax_pool();
    write_specific(
        &pool,
        aid,
        &mk,
        r#"{"region":"cn","custom_keep":"preserved"}"#,
    );

    let meta = MiniMaxAccountMeta {
        real_user_id: Some("u-123".into()),
        op_group_id: Some("grp-1".into()),
        token_plan_tier: Some("pro".into()),
        credit_balance: Some("42.50".into()),
        email: Some("dev@example.com".into()),
        ..Default::default()
    };

    // claimed_today == false must NOT set last_checkin_date
    let not_claimed = DailyCheckinSummary {
        already_claimed: false,
        claimed_today: false,
        points_claimed: 0,
        streak_days: 1,
        message: "upcoming".into(),
    };
    persist_minimax_checkin(
        &pool,
        &mk,
        aid,
        &PersistCheckinInput {
            meta: &meta,
            summary: Some(&not_claimed),
            checkin_date: "2026-12-11",
            final_email: meta.email.as_deref(),
            final_label: "dev@example.com",
        },
    )
    .expect("persist unclaimed");

    let plain = read_specific(&pool, aid, &mk).expect("read specific");
    let map: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(&plain).expect("parse map");
    assert_eq!(
        map.get("custom_keep").and_then(|v| v.as_str()),
        Some("preserved")
    );
    assert_eq!(map.get("region").and_then(|v| v.as_str()), Some("cn"));
    assert!(
        !map.contains_key("last_checkin_date"),
        "last_checkin_date must not be set when claimed_today == false"
    );

    // claimed_today == true sets last_checkin_date
    let claimed = DailyCheckinSummary {
        already_claimed: false,
        claimed_today: true,
        points_claimed: 30,
        streak_days: 4,
        message: "claimed".into(),
    };
    persist_minimax_checkin(
        &pool,
        &mk,
        aid,
        &PersistCheckinInput {
            meta: &meta,
            summary: Some(&claimed),
            checkin_date: "2026-12-11",
            final_email: meta.email.as_deref(),
            final_label: "dev@example.com",
        },
    )
    .expect("persist claimed");

    let plain2 = read_specific(&pool, aid, &mk).expect("read specific 2");
    let map2: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(&plain2).expect("parse map 2");
    assert_eq!(
        map2.get("last_checkin_date").and_then(|v| v.as_str()),
        Some("2026-12-11")
    );
    assert_eq!(map2.get("streak_days").and_then(|v| v.as_u64()), Some(4));
}

#[test]
fn persist_minimax_checkin_fails_closed_on_corrupt_blob() {
    let (pool, aid, mk) = minimax_pool();
    {
        let conn = pool.open_connection().expect("open conn");
        conn.execute(
            "UPDATE accounts SET oauth_provider_specific = 'not-valid-ciphertext' WHERE id = ?1",
            rusqlite::params![aid.0],
        )
        .expect("corrupt blob");
    }

    let meta = MiniMaxAccountMeta {
        real_user_id: Some("u-123".into()),
        ..Default::default()
    };
    persist_minimax_checkin(
        &pool,
        &mk,
        aid,
        &PersistCheckinInput {
            meta: &meta,
            summary: None,
            checkin_date: "2026-12-11",
            final_email: None,
            final_label: "MiniMax User u-123",
        },
    )
    .expect("fail-closed returns Ok without overwriting");

    let conn = pool.open_connection().expect("open conn");
    let raw: String = conn
        .query_row(
            "SELECT oauth_provider_specific FROM accounts WHERE id = ?1",
            rusqlite::params![aid.0],
            |r| r.get(0),
        )
        .expect("read raw");
    assert_eq!(raw, "not-valid-ciphertext");
}

#[test]
fn run_account_checkin_errors_when_real_user_id_missing() {
    let _guard = openproxy_adapters::spoofer::MINIMAX_TEST_LOCK
        .lock()
        .expect("lock");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("rt");
    let res = rt.block_on(async {
        let (pool, aid, mk) = minimax_pool();
        let upstream = UpstreamClient::new();
        let registry = Arc::new(OAuthProviderRegistry::new());

        // Local mock server returning 404 for /v1/api/user/info so identity resolution fails.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf).await;
                let _ = stream
                    .write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                    )
                    .await;
                let _ = stream.shutdown().await;
            }
        });

        unsafe {
            std::env::set_var(
                "OPENPROXY_MINIMAX_GATEWAY_BASE_URL",
                format!("http://{addr}"),
            );
        }
        let res = run_account_checkin_with_proxy(&pool, &upstream, &mk, &registry, aid, None, None).await;
        unsafe {
            std::env::remove_var("OPENPROXY_MINIMAX_GATEWAY_BASE_URL");
        }
        res
    });

    let err = res.expect_err("must fail instead of falling back to user_id = 0");
    assert!(
        matches!(err, CoreError::Auth(_)),
        "expected CoreError::Auth, got: {err:?}"
    );
}

#[test]
fn persist_minimax_checkin_treats_empty_string_as_empty_map() {
    let (pool, aid, mk) = minimax_pool();
    {
        let conn = pool.open_connection().expect("open conn");
        conn.execute(
            "UPDATE accounts SET oauth_provider_specific = '' WHERE id = ?1",
            rusqlite::params![aid.0],
        )
        .expect("seed empty string");
    }

    let meta = MiniMaxAccountMeta {
        real_user_id: Some("u-empty".into()),
        email: Some("empty@example.com".into()),
        ..Default::default()
    };
    let claimed = DailyCheckinSummary {
        already_claimed: false,
        claimed_today: true,
        points_claimed: 15,
        streak_days: 2,
        message: "claimed".into(),
    };
    persist_minimax_checkin(
        &pool,
        &mk,
        aid,
        &PersistCheckinInput {
            meta: &meta,
            summary: Some(&claimed),
            checkin_date: "2026-12-11",
            final_email: meta.email.as_deref(),
            final_label: "empty@example.com",
        },
    )
    .expect("empty string column must be treated as None");

    let plain = read_specific(&pool, aid, &mk).expect("read specific");
    let map: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(&plain).expect("parse map");
    assert_eq!(
        map.get("real_user_id").and_then(|v| v.as_str()),
        Some("u-empty")
    );
    assert_eq!(
        map.get("last_checkin_date").and_then(|v| v.as_str()),
        Some("2026-12-11")
    );
}

#[test]
fn failure_cooldown_blocks_until_expiry_and_skips_upstream() {
    let now = std::time::Instant::now();
    let aid = AccountId(99_001);
    clear_failure_cooldown(aid);
    assert!(failure_cooldown_remaining_at(aid, now).is_none());

    record_failure_cooldown_at(aid, now, std::time::Duration::from_secs(900));
    assert!(failure_cooldown_remaining_at(aid, now + std::time::Duration::from_secs(10)).is_some());
    assert!(
        failure_cooldown_remaining_at(aid, now + std::time::Duration::from_secs(901)).is_none()
    );

    // Re-arm and verify run_account_checkin_with_proxy returns Ok no-op without touching DB/network.
    record_failure_cooldown_at(
        aid,
        std::time::Instant::now(),
        std::time::Duration::from_secs(900),
    );
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("rt");
    let summary = rt
        .block_on(async {
            let (pool, _seeded_id, mk) = minimax_pool();
            let upstream = UpstreamClient::new();
            let registry = Arc::new(OAuthProviderRegistry::new());
            run_account_checkin_with_proxy(&pool, &upstream, &mk, &registry, aid, None, None).await
        })
        .expect("cooldown must return Ok no-op");
    clear_failure_cooldown(aid);
    assert!(!summary.claimed_today);
    assert_eq!(summary.points_claimed, 0);
    assert!(summary.message.contains("cooldown"));
}

#[test]
fn run_account_checkin_early_returns_when_checked_in_and_enriched() {
    let _guard = openproxy_adapters::spoofer::MINIMAX_TEST_LOCK
        .lock()
        .expect("lock");
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("rt");
    let summary = rt
        .block_on(async {
            let (pool, aid, mk) = minimax_pool();
            let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
            {
                let conn = pool.open_connection().expect("open conn");
                conn.execute(
                    "UPDATE accounts SET label = 'alice@example.com' WHERE id = ?1",
                    rusqlite::params![aid.0],
                )
                .expect("seed label");
            }
            write_specific(
                &pool,
                aid,
                &mk,
                &format!(
                    r#"{{"real_user_id":"u-555","email":"alice@example.com","credit_balance":"100","last_checkin_date":"{today}","streak_days":5}}"#
                ),
            );
            clear_failure_cooldown(aid);

            // Point gateway to an unroutable port so any upstream HTTP call would fail.
            unsafe {
                std::env::set_var("OPENPROXY_MINIMAX_GATEWAY_BASE_URL", "http://127.0.0.1:1");
            }
            let upstream = UpstreamClient::new();
            let registry = Arc::new(OAuthProviderRegistry::new());
            let res =
                run_account_checkin_with_proxy(&pool, &upstream, &mk, &registry, aid, None, None)
                    .await;
            unsafe {
                std::env::remove_var("OPENPROXY_MINIMAX_GATEWAY_BASE_URL");
            }
            res
        })
        .expect("early return must succeed without calling upstream");

    assert!(summary.already_claimed);
    assert!(summary.claimed_today);
    assert_eq!(summary.streak_days, 5);
    assert_eq!(summary.points_claimed, 0);
}

#[test]
fn inflight_locks_prune_dead_weak_entries() {
    let transient_id = AccountId(88_001);
    let survivor_id = AccountId(88_002);

    {
        let lock = account_inflight_lock(transient_id);
        assert_eq!(Arc::strong_count(&lock), 1);
    }
    // After dropping `lock`, calling `account_inflight_lock` for another id prunes dead Weak entries.
    let _survivor = account_inflight_lock(survivor_id);
    let map_mutex = INFLIGHT_LOCKS.get().expect("inflight map initialized");
    let guard = map_mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    assert!(
        !guard.contains_key(&transient_id.0),
        "dropped account lock must be pruned from INFLIGHT_LOCKS"
    );
    assert!(guard.contains_key(&survivor_id.0));
}
