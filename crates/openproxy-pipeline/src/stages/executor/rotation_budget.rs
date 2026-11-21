//! Deadline compartido por el race inicial, los retries y el fallback secuencial.

use crate::{PipelineRequest, StreamSink};
use openproxy_types::CancelReason;
use std::time::Duration;
use tokio::{sync::watch, task::JoinHandle, time::Instant};

pub(super) struct RotationBudget(JoinHandle<()>);

impl RotationBudget {
    pub(super) fn start(req: &mut PipelineRequest, ms: u64) -> Self {
        let mut original = req.client_disconnected.clone();
        let initial_reason = *original.borrow_and_update();
        let (tx, rx) = watch::channel(initial_reason);
        req.client_disconnected = rx;
        let direct_sink = match &req.stream_sink {
            Some(StreamSink::Direct(sink)) => Some(sink.clone()),
            _ => None,
        };
        let deadline = Instant::now() + Duration::from_millis(ms);
        let combo_id = req.combo_id.0;
        let request_id = req.request_id;
        Self(tokio::spawn(async move {
            if initial_reason.is_some() {
                return;
            }
            let external_cancel = async {
                // Cerrar el sender sin señal no significa desconexión.
                if let Ok(reason) = original.wait_for(Option::is_some).await {
                    return *reason;
                }
                std::future::pending().await
            };
            tokio::pin!(external_cancel);
            let reason = tokio::select! {
                biased;
                reason = &mut external_cancel => reason,
                () = tokio::time::sleep_until(deadline) => {
                    if direct_sink.as_ref().is_none_or(|sink| sink.expire_before_output()) {
                        tracing::warn!(combo_id, %request_id, rotation_budget_ms = ms,
                            "combo rotation deadline exceeded before client response");
                        Some(CancelReason::WatchdogTimeout)
                    } else {
                        external_cancel.await
                    }
                }
            };
            tx.send_replace(reason);
        }))
    }
}

impl Drop for RotationBudget {
    fn drop(&mut self) {
        self.0.abort();
    }
}
