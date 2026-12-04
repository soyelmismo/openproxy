use super::super::proxies::tests::create_test_state;
use super::*;

#[tokio::test]
async fn create_source_succeeds_even_when_supervisor_is_closed() {
    let (state, _temp_dir) = create_test_state().await;
    state
        .shutdown_usage_worker()
        .await
        .expect("shutdown usage worker");

    let input = CreateProxySourceInput {
        name: "test-source".to_string(),
        url: "https://example.com/proxies.txt".to_string(),
        priority: None,
        active: None,
        default_protocol: None,
    };

    let res = create_source(
        axum::extract::State(state.clone()),
        DbWriter(Arc::clone(state.db_pool())),
        Json(input),
    )
    .await;

    assert!(
        res.is_ok(),
        "persisted proxy source creation must not fail when followup sync is rejected: {:?}",
        res.err()
    );
    let src = res.unwrap().0;
    assert_eq!(src.name, "test-source");
    assert_eq!(state.supervisor().task_count(), 0);
}

fn source_for_sync_test(is_builtin: bool) -> ProxySource {
    ProxySource {
        id: "source-id".into(),
        name: "source".into(),
        url: "https://example.com/proxies.txt".into(),
        priority: 0,
        active: true,
        is_builtin,
        default_protocol: Some("http".into()),
        proxies_total: 0,
        proxies_alive: 0,
        proxies_dead: 0,
        proxies_unknown: 0,
        created_at: String::new(),
        updated_at: String::new(),
    }
}

#[test]
fn source_update_resyncs_when_custom_default_protocol_changes() {
    let old = source_for_sync_test(false);
    let mut updated = old.clone();
    updated.default_protocol = Some("socks5".into());
    assert!(should_sync_source_update(Some(&old), &updated));

    let mut inactive = updated.clone();
    inactive.active = false;
    assert!(!should_sync_source_update(Some(&old), &inactive));

    let mut builtin = updated;
    builtin.is_builtin = true;
    assert!(!should_sync_source_update(Some(&old), &builtin));
}

#[test]
fn source_update_does_not_resync_for_noop_or_priority_change() {
    let old = source_for_sync_test(false);
    assert!(!should_sync_source_update(Some(&old), &old));
    let mut updated = old.clone();
    updated.priority = 10;
    assert!(!should_sync_source_update(Some(&old), &updated));
}
