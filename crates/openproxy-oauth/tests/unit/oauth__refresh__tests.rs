use super::*;

#[test]
fn mutex_for_account_serializes_same_account_id_regardless_of_provider_alias() {
    let coordinator = TokenRefreshCoordinator::new();
    let m1 = coordinator.mutex_for_account(AccountId(42));
    let m2 = coordinator.mutex_for_account(AccountId(42));
    let m_other = coordinator.mutex_for_account(AccountId(43));

    assert!(
        Arc::ptr_eq(&m1, &m2),
        "same AccountId must share a single refresh mutex"
    );
    assert!(
        !Arc::ptr_eq(&m1, &m_other),
        "distinct AccountIds must get independent refresh mutexes"
    );
}

#[tokio::test]
async fn persist_discovered_cli_token_encrypts_in_sqlite_and_maps_token_response() {
    let conn = openproxy_db::testing::open_in_memory();
    conn.execute(
        "INSERT OR IGNORE INTO providers (id, name, base_url, auth_type, format)              VALUES ('claude-code', 'Claude Code', 'https://api.anthropic.com', 'oauth', 'anthropic')",
        [],
    )
    .unwrap();

    let master_key = openproxy_db::secrets::MasterKey::generate().unwrap();
    let account_id = openproxy_db::accounts::create(
        &conn,
        &openproxy_types::ids::ProviderId::new("claude-code"),
        None,
        &master_key,
        Some("cli-sync-test"),
        0,
        None,
    )
    .unwrap();
    let shared = Arc::new(parking_lot::Mutex::new(conn));

    let discovered = crate::account_scanner::DiscoveredAccount {
        provider_id: "claude-code".to_string(),
        label: "claude-code@alice@example.com".to_string(),
        access_token: "sk-ant-fresh-from-disk".to_string(),
        refresh_token: Some("rt-fresh-from-disk".to_string()),
        email: Some("alice@example.com".to_string()),
        source_path: std::path::PathBuf::from("/tmp/.credentials.json"),
        oauth_provider_specific: Some(r#"{"account_uuid":"acc-7"}"#.to_string()),
        expires_at: Some("2099-01-01T00:00:00Z".to_string()),
    };

    persist_discovered_cli_token(
        DbRef::Shared(&shared),
        account_id,
        &std::sync::Arc::new(master_key.clone()),
        &discovered,
    )
    .await
    .expect("persist discovered token");

    {
        let guard = shared.lock();
        let stored_at =
            openproxy_db::accounts::decrypt_access_token(&guard, account_id, &master_key)
                .expect("decrypt access_token");
        let stored_rt =
            openproxy_db::accounts::decrypt_refresh_token(&guard, account_id, &master_key)
                .expect("decrypt refresh_token");
        let acc = openproxy_db::accounts::get(&guard, account_id, &master_key)
            .expect("get account")
            .expect("account exists");

        assert_eq!(stored_at, "sk-ant-fresh-from-disk");
        assert_eq!(stored_rt.as_deref(), Some("rt-fresh-from-disk"));
        assert_eq!(acc.email.as_deref(), Some("alice@example.com"));
        assert_eq!(acc.expires_at.as_deref(), Some("2099-01-01T00:00:00Z"));
    }

    let resp = discovered_to_token_response(discovered);
    assert_eq!(resp.access_token, "sk-ant-fresh-from-disk");
    assert_eq!(resp.refresh_token.as_deref(), Some("rt-fresh-from-disk"));
    assert_eq!(resp.token_type, "Bearer");
    assert_eq!(resp.expires_in, None);
    assert_eq!(resp.scope, None);
    assert_eq!(resp.id_token, None);
}

#[tokio::test]
async fn refresh_and_store_persists_rotated_tokens_even_if_caller_is_cancelled() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let conn = openproxy_db::testing::open_in_memory();
    conn.execute(
        "INSERT OR IGNORE INTO providers (id, name, base_url, auth_type, format)              VALUES ('codex', 'Codex', 'https://auth.openai.com', 'oauth', 'openai')",
        [],
    )
    .unwrap();

    let master_key = openproxy_db::secrets::MasterKey::generate().unwrap();
    let account_id = openproxy_db::accounts::create(
        &conn,
        &openproxy_types::ids::ProviderId::new("codex"),
        None,
        &master_key,
        Some("cancel-safe-test"),
        0,
        None,
    )
    .unwrap();
    store_oauth_tokens(
        &conn,
        account_id,
        &master_key,
        StoreOAuthTokensParams {
            access_token: "at-stale",
            refresh_token: Some("rt-single-use-v1"),
            token_type: "Bearer",
            expires_at: Some("2000-01-01T00:00:00Z"),
            scope: None,
            provider_specific: None,
            email: None,
        },
    )
    .unwrap();
    let shared = Arc::new(parking_lot::Mutex::new(conn));

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind local mock");
    let addr = listener.local_addr().expect("local_addr");
    let (req_seen_tx, req_seen_rx) = tokio::sync::oneshot::channel::<()>();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();

    tokio::spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            let mut buf = [0u8; 2048];
            let _ = stream.read(&mut buf).await;
            let _ = req_seen_tx.send(());
            let _ = release_rx.await;
            let body = r#"{"access_token":"at-rotated-v2","refresh_token":"rt-rotated-v2","token_type":"Bearer","expires_in":3600}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes()).await;
            let _ = stream.shutdown().await;
        }
    });

    let provider = OAuthProviderEnum::Codex(
        crate::oauth::codex::CodexOAuthProvider::with_base_url(format!("http://{addr}")),
    );
    let upstream = UpstreamClient::new();
    let coordinator = TokenRefreshCoordinator::new();

    {
        let mut fut = Box::pin(coordinator.refresh_and_store(OAuthRefreshParams {
            provider_id: "codex",
            provider,
            refresh_token: "rt-single-use-v1",
            upstream_client: &upstream,
            account_id,
            db: DbRef::Shared(&shared),
            master_key: &master_key,
            force: false,
        }));

        tokio::select! {
            res = &mut fut => panic!("refresh finished before server released response: {res:?}"),
            _ = req_seen_rx => {
                // Drop caller future while upstream refresh is in flight.
            }
        }
    }

    // Now let the upstream return the rotated refresh token.
    let _ = release_tx.send(());

    // Poll DB until the detached task completes persistence.
    let mut persisted_rt = None;
    let mut persisted_at = String::new();
    for _ in 0..100 {
        {
            let guard = shared.lock();
            persisted_at =
                openproxy_db::accounts::decrypt_access_token(&guard, account_id, &master_key)
                    .unwrap();
            persisted_rt =
                openproxy_db::accounts::decrypt_refresh_token(&guard, account_id, &master_key)
                    .unwrap();
        }
        if persisted_rt.as_deref() == Some("rt-rotated-v2") {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }

    assert_eq!(persisted_at, "at-rotated-v2");
    assert_eq!(persisted_rt.as_deref(), Some("rt-rotated-v2"));
}
