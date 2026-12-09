//! Gateway-side supervisor for the embed worker.
//!
//! Uses `EngineSupervisor` from `native_engine_common`: a bounded job queue, a
//! resident worker spawned on demand, and an idle timeout that kills the child
//! and releases native memory. Nothing is loaded at startup.

use super::worker::{self, Client};
use super::{CoreError, EmbedRequest, EmbedResponse, EmbedTask, Settings, split_rows};

crate::adapters::native_engine_common::define_engine_lifecycle!(
    label: "embed",
    thread_name: "embed-supervisor",
    idle_env: "OPENPROXY_EMBED_IDLE_TIMEOUT_MINUTES",
    recv_timeout_secs: 1800,
    call_timeout_secs: 120,
    unavail_msg: "embed worker unavailable",
    req_ty: EmbedRequest,
    resp_ty: EmbedResponse,
    settings_ty: Settings,
    ensure_fn: super::assets::ensure,
    client_ty: Client
);

struct ZeroizeEmbedResponseGuard {
    inner: Option<EmbedResponse>,
    zdr: bool,
}

impl Drop for ZeroizeEmbedResponseGuard {
    fn drop(&mut self) {
        if self.zdr
            && let Some(ref mut resp) = self.inner
        {
            super::types::zeroize_f32_vec(&mut resp.embeddings);
        }
    }
}

/// Embed one multimodal batch. `dimensions` 0 means "model dimension".
///
/// Returns one normalized vector per input, in input order.
pub async fn execute_embedding(
    inputs: Vec<super::EmbedInput>,
    task: EmbedTask,
    dimensions: usize,
) -> Result<Vec<Vec<f32>>, CoreError> {
    execute_embedding_with_zdr(inputs, task, dimensions, false).await
}

/// Embed one multimodal batch with explicit ZDR (Zero Data Retention) hygiene.
///
/// When `zdr` is true, `EmbedRequest` wipes all inputs on `Drop` (including on
/// validation failure, supervisor/IPC error, or task cancellation), the IPC
/// response buffer is wrapped in an RAII drop guard inside `spawn_blocking`,
/// and worker error details are sanitized.
pub async fn execute_embedding_with_zdr(
    inputs: Vec<super::EmbedInput>,
    task: EmbedTask,
    dimensions: usize,
    zdr: bool,
) -> Result<Vec<Vec<f32>>, CoreError> {
    let expected = inputs.len();
    let request = super::types::build_request_with_zdr(inputs, task, dimensions, zdr);
    worker::validate_request(&request)?;
    let response_guard = tokio::task::spawn_blocking(move || {
        submit(Some(request), Settings::default())
            .map(|opt| ZeroizeEmbedResponseGuard { inner: opt, zdr })
    })
    .await
    .map_err(|e| {
        if zdr {
            CoreError::Internal("embed_engine join error".into())
        } else {
            CoreError::Internal(format!("embed_engine join error: {e}"))
        }
    })?
    .map_err(|e| {
        if zdr {
            CoreError::Internal("embed_engine execution error".into())
        } else {
            CoreError::Internal(format!("embed_engine execution error: {e}"))
        }
    })?;
    let response = response_guard
        .inner
        .as_ref()
        .ok_or_else(|| CoreError::Internal("embed worker returned no response".into()))?;
    split_rows(response, expected)
}

/// Convenience wrapper for the common text-only case.
pub async fn execute_text_embedding(
    texts: Vec<String>,
    task: EmbedTask,
    dimensions: usize,
) -> Result<Vec<Vec<f32>>, CoreError> {
    let inputs = texts
        .into_iter()
        .map(|text| super::EmbedInput::Text { text })
        .collect();
    execute_embedding(inputs, task, dimensions).await
}

#[cfg(test)]
#[path = "../../../tests/unit/adapters__embed_engine__lifecycle.rs"]
mod tests;
