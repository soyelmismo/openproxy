//! Corroborate a complete, branch-pinned read before any ledger write.

use super::{
    BaseRpc, CreditsWatcherService, ReadChunk,
    rpc_pool::{RpcPool, is_log_range_limit, sanitize_reason},
};
use openproxy_adapters::upstream::CancellationToken;
use std::sync::Arc;
use std::time::Duration;

/// Individual wall-clock budget per corroborating peer so a single stalled
/// endpoint cannot starve the remaining peers in the pool.
pub(super) const RPC_PEER_CORROBORATION_BUDGET: Duration = Duration::from_secs(18);

enum PeerAttempt {
    Verified(ReadChunk),
    BehindHead { head: i64 },
}

#[derive(Debug)]
pub(super) enum CorroborationError {
    Cancelled,
    WaitingForPeers { max_peer_head: i64 },
    ChunkTooLarge { max_peer_chunk: i64 },
    Disagreement(String),
    Unavailable(String),
}

impl CreditsWatcherService {
    pub(super) async fn verify_chunk_with_peer(
        &self,
        rpc_pool: &mut RpcPool,
        source: usize,
        (from, to): (i64, i64),
        parent: Option<&str>,
        candidate: &ReadChunk,
        cancel: &CancellationToken,
    ) -> Result<(), CorroborationError> {
        let mut disagreement = false;
        let mut max_behind_head: Option<i64> = None;
        let mut max_skipped_peer_chunk: Option<i64> = None;
        let source_canonical = rpc_pool.canonical_url(source).map(str::to_owned);
        let span = to.saturating_sub(from).saturating_add(1);
        for peer in rpc_pool.ready_indices() {
            if cancel.is_cancelled() {
                return Err(CorroborationError::Cancelled);
            }
            if peer == source
                || source_canonical
                    .as_deref()
                    .is_some_and(|src| rpc_pool.canonical_url(peer) == Some(src))
            {
                continue;
            }
            let Some((url, peer_chunk)) = rpc_pool.ready(peer) else {
                continue;
            };
            if span > peer_chunk {
                max_skipped_peer_chunk = Some(
                    max_skipped_peer_chunk.map_or(peer_chunk, |prev: i64| prev.max(peer_chunk)),
                );
                tracing::debug!(
                    peer,
                    peer_chunk,
                    span,
                    "skipping corroborating peer whose chunk cap is smaller than candidate range"
                );
                continue;
            }
            let peer_cancel = cancel.child();
            let rpc = BaseRpc::new(url, Arc::clone(&self.upstream_client))
                .with_cancel(peer_cancel.clone());
            let attempt = tokio::time::timeout(RPC_PEER_CORROBORATION_BUDGET, async {
                if rpc.chain_id().await? != self.config.chain_id {
                    return Err("wrong chain".to_string());
                }
                let (head, head_hash) = rpc.finalized_identity().await?;
                if head < to {
                    return Ok(PeerAttempt::BehindHead { head });
                }
                if rpc.block_identity(head).await?.0 != head_hash {
                    return Err("peer cannot verify its finalized head".into());
                }
                let read = self.read_chunk(&rpc, from, to, parent).await?;
                if head == to && read.end_hash != head_hash {
                    return Err("peer scan disagrees with its finalized head".into());
                }
                Ok(PeerAttempt::Verified(read))
            })
            .await;

            match attempt {
                Ok(Ok(PeerAttempt::Verified(read))) => {
                    if candidate.end_hash == read.end_hash
                        && candidate.transfers == read.transfers
                        && candidate.removed_logs == read.removed_logs
                        && candidate.ignored == read.ignored
                        && candidate.timestamps == read.timestamps
                    {
                        rpc_pool.succeeded(peer);
                        return Ok(());
                    }
                    disagreement = true;
                }
                Ok(Ok(PeerAttempt::BehindHead { head })) => {
                    // Lagging behind `to` is not an endpoint health failure.
                    max_behind_head =
                        Some(max_behind_head.map_or(head, |prev: i64| prev.max(head)));
                }
                Ok(Err(reason)) => {
                    if cancel.is_cancelled() {
                        return Err(CorroborationError::Cancelled);
                    }
                    if is_log_range_limit(&reason) && to > from {
                        rpc_pool.limit_chunk(peer, span / 2);
                    }
                    tracing::debug!(
                        peer,
                        reason = %sanitize_reason(&reason),
                        "peer corroboration failed"
                    );
                    rpc_pool.failed_with_reason(peer, &reason);
                }
                Err(_) => {
                    peer_cancel.cancel();
                    if cancel.is_cancelled() {
                        return Err(CorroborationError::Cancelled);
                    }
                    tracing::debug!(peer, "peer corroboration timed out");
                    rpc_pool.failed_with_reason(peer, "peer corroboration deadline exceeded");
                }
            }
        }
        if cancel.is_cancelled() {
            return Err(CorroborationError::Cancelled);
        }
        if disagreement {
            Err(CorroborationError::Disagreement(
                "checkout RPC sources disagree on finalized checkout events".into(),
            ))
        } else if let Some(max_peer_head) = max_behind_head {
            Err(CorroborationError::WaitingForPeers { max_peer_head })
        } else if let Some(max_peer_chunk) = max_skipped_peer_chunk {
            Err(CorroborationError::ChunkTooLarge { max_peer_chunk })
        } else {
            Err(CorroborationError::Unavailable(
                "checkout RPC has no corroborating finalized source".into(),
            ))
        }
    }
}
