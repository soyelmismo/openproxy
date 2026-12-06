//! Corroborate a complete, branch-pinned read before any ledger write.

use super::{BaseRpc, CreditsWatcherService, ReadChunk, rpc_pool::RpcPool};
use openproxy_adapters::upstream::CancellationToken;
use std::sync::Arc;
use std::time::Duration;

/// Individual wall-clock budget per corroborating peer so a single stalled
/// endpoint cannot starve the remaining peers in the pool.
const RPC_PEER_CORROBORATION_BUDGET: Duration = Duration::from_secs(10);

enum PeerAttempt {
    Verified(ReadChunk),
    BehindHead,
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
    ) -> Result<(), String> {
        let mut disagreement = false;
        let source_canonical = rpc_pool.canonical_url(source).map(str::to_owned);
        for peer in 0..rpc_pool.len() {
            if cancel.is_cancelled() {
                return Err("credits watcher cancelled".into());
            }
            if peer == source
                || source_canonical
                    .as_deref()
                    .is_some_and(|src| rpc_pool.canonical_url(peer) == Some(src))
            {
                continue;
            }
            let Some((url, _)) = rpc_pool.ready(peer) else {
                continue;
            };
            let peer_cancel = cancel.child();
            let rpc = BaseRpc::new(url, Arc::clone(&self.upstream_client))
                .with_cancel(peer_cancel.clone());
            let attempt = tokio::time::timeout(RPC_PEER_CORROBORATION_BUDGET, async {
                if rpc.chain_id().await? != self.config.chain_id {
                    return Err("wrong chain".to_string());
                }
                let (head, head_hash) = rpc.finalized_identity().await?;
                if head < to {
                    return Ok(PeerAttempt::BehindHead);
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
                Ok(Ok(PeerAttempt::BehindHead)) => {
                    // Lagging behind `to` is not an endpoint health failure.
                }
                Ok(Err(_)) => {
                    rpc_pool.failed(peer);
                }
                Err(_) => {
                    peer_cancel.cancel();
                    rpc_pool.failed(peer);
                }
            }
        }
        Err(if disagreement {
            "checkout RPC sources disagree on finalized checkout events".into()
        } else {
            "checkout RPC has no corroborating finalized source".into()
        })
    }
}
