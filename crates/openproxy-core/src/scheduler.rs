//! Shared periodic background scheduler loop with cooperative cancellation.

use std::future::Future;
use std::time::Duration;
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;

/// Runs `cycle_fn` periodically every `interval_secs` after an optional
/// `initial_delay_secs` boot delay, stopping cleanly when `cancel` is triggered.
pub(crate) async fn run_periodic_scheduler<F, Fut>(
    tag: &'static str,
    initial_delay_secs: u64,
    interval_secs: u64,
    cancel: CancellationToken,
    mut cycle_fn: F,
) where
    F: FnMut(CancellationToken) -> Fut,
    Fut: Future<Output = ()>,
{
    if initial_delay_secs > 0 {
        tokio::select! {
            () = cancel.cancelled() => {
                tracing::info!("[{tag}] Scheduler cancelled during initial delay");
                return;
            }
            () = sleep(Duration::from_secs(initial_delay_secs)) => {}
        }
    }

    loop {
        if cancel.is_cancelled() {
            tracing::info!("[{tag}] Scheduler shutting down");
            break;
        }

        cycle_fn(cancel.clone()).await;

        tokio::select! {
            () = cancel.cancelled() => {
                tracing::info!("[{tag}] Scheduler shutting down");
                break;
            }
            () = sleep(Duration::from_secs(interval_secs)) => {}
        }
    }
}
