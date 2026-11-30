use super::run_periodic_checkin_scheduler;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio_util::sync::CancellationToken;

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
