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
