use super::super::proxies::tests::create_test_state;
use super::*;

#[tokio::test]
async fn background_provider_refresh_rejected_when_supervisor_is_closed() {
    let (state, _temp_dir) = create_test_state().await;
    state.shutdown_usage_worker().await.expect("clean shutdown");

    spawn_background_provider_refresh(state.clone(), "openai".to_string(), None);
    assert_eq!(state.supervisor().task_count(), 0);
}

#[tokio::test]
async fn spawn_favicon_fetch_rejected_when_supervisor_is_closed() {
    let (state, _temp_dir) = create_test_state().await;
    state.shutdown_usage_worker().await.expect("clean shutdown");

    let pid = ProviderId::new("openai");
    spawn_favicon_fetch_if_needed(&state, &pid);
    assert_eq!(state.supervisor().task_count(), 0);
}
