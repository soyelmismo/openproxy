use super::logs::{DecodedLog, TRANSFER_TOPIC, decode_log, parse_quantity};
use super::{MAX_BLOCK_TIME_SEARCH_STEPS, UsdcTransfer};
use std::sync::Arc;

/// Minimal JSON-RPC client over the workspace HTTP stack.
pub struct BaseRpc {
    url: String,
    client: Arc<openproxy_adapters::upstream::UpstreamClient>,
    cancel: openproxy_adapters::upstream::CancellationToken,
}

impl BaseRpc {
    #[must_use]
    pub fn new(url: String, client: Arc<openproxy_adapters::upstream::UpstreamClient>) -> Self {
        Self {
            url,
            client,
            cancel: openproxy_adapters::upstream::CancellationToken::new(),
        }
    }

    #[must_use]
    pub fn with_cancel(mut self, cancel: openproxy_adapters::upstream::CancellationToken) -> Self {
        self.cancel = cancel;
        self
    }

    async fn call(
        &self,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let payload = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": method,
            "params": params,
        });
        let body = bytes::Bytes::from(
            serde_json::to_vec(&payload).map_err(|e| format!("serialize rpc payload: {e}"))?,
        );
        let req = openproxy_adapters::upstream::UpstreamRequest::post_json(&self.url, body)
            .with_header(
                http::header::CONTENT_TYPE,
                http::HeaderValue::from_static("application/json"),
            );
        let cancel = self.cancel.child();
        let read = async {
            let resp = self
                .client
                .call(
                    req,
                    openproxy_adapters::upstream::TimeoutProfile::ModelDiscovery,
                    cancel.clone(),
                )
                .await
                .map_err(|_| format!("rpc {method} transport error"))?;
            let status = resp.status;
            if !status.is_success() {
                return Err(format!("rpc {method} HTTP {}", status.as_u16()));
            }
            resp.collect()
                .await
                .map_err(|_| format!("rpc {method} body error"))
        };
        let raw = match tokio::time::timeout(std::time::Duration::from_secs(5), read).await {
            Ok(result) => result?,
            Err(_) => {
                cancel.cancel();
                return Err(format!("rpc {method} timed out"));
            }
        };
        let parsed: serde_json::Value =
            serde_json::from_slice(&raw).map_err(|_| format!("rpc {method} invalid JSON"))?;
        if let Some(err) = parsed.get("error") {
            if method == "eth_getLogs" && super::rpc_pool::is_provider_log_range_limit(err) {
                return Err("rpc eth_getLogs explicit range limit".into());
            }
            let code = err.get("code").and_then(serde_json::Value::as_i64);
            return Err(format!("rpc {method} JSON-RPC error (code {code:?})"));
        }
        parsed
            .get("result")
            .cloned()
            .ok_or_else(|| format!("rpc {method} returned no result"))
    }

    /// `eth_chainId` as an integer.
    ///
    /// # Errors
    /// Transport, RPC or malformed-quantity failures.
    pub async fn chain_id(&self) -> Result<u64, String> {
        let v = self.call("eth_chainId", serde_json::json!([])).await?;
        let raw = v.as_str().ok_or("eth_chainId is not a string")?;
        u64::try_from(parse_quantity(raw)?).map_err(|_| "negative chain id".into())
    }

    pub(super) async fn finalized_identity(&self) -> Result<(i64, String), String> {
        let block = self
            .call(
                "eth_getBlockByNumber",
                serde_json::json!(["finalized", false]),
            )
            .await?;
        let number = parse_quantity(
            block
                .get("number")
                .and_then(serde_json::Value::as_str)
                .ok_or("RPC has no finalized head number")?,
        )?;
        let hash = super::logs::block_hash(
            block
                .get("hash")
                .and_then(serde_json::Value::as_str)
                .ok_or("RPC has no finalized head hash")?,
        )?;
        Ok((number, hash))
    }

    /// Block number for a tag (`safe`, `finalized`) or an exact hex number.
    /// `Ok(None)` when the node returns `null` for the tag.
    ///
    /// # Errors
    /// Transport, RPC or malformed-quantity failures.
    pub async fn block_number(&self, tag: &str) -> Result<Option<i64>, String> {
        let v = self
            .call("eth_getBlockByNumber", serde_json::json!([tag, false]))
            .await?;
        if v.is_null() {
            return Ok(None);
        }
        let raw = v
            .get("number")
            .and_then(serde_json::Value::as_str)
            .ok_or("block missing number")?;
        parse_quantity(raw).map(Some)
    }

    /// Canonical head to scan: `safe`, else `finalized`.
    ///
    /// Both tags are reorg-resistant commitments. `latest` is deliberately NOT
    /// a fallback: "latest minus N blocks" is a heuristic, not finality, and a
    /// reorg after crediting would mean paying out for a transfer that no
    /// longer exists. No safe/finalized head means fail closed.
    ///
    /// The residual reorg window between `safe` and `finalized` is covered by
    /// the post-scan reorg audit ([`CreditsWatcherService::audit_reorged_credits`]):
    /// payments credited from blocks that later vanish are detected and
    /// CRITICAL-logged instead of silently persisting.
    ///
    /// # Errors
    /// Neither the `safe` nor the `finalized` tag yields a block.
    pub async fn finality_head(&self) -> Result<(i64, &'static str), String> {
        match self.block_number("safe").await {
            Ok(Some(n)) => return Ok((n, "safe")),
            Ok(None) => tracing::warn!("rpc returned a null `safe` block; trying `finalized`"),
            Err(e)
                if e.contains("HTTP ")
                    || e.contains("timed out")
                    || e.contains("transport error")
                    || e.contains("Some(429)") =>
            {
                return Err(e);
            }
            Err(e) => tracing::warn!(error = %e, "`safe` tag unavailable; trying `finalized`"),
        }
        match self.block_number("finalized").await {
            Ok(Some(n)) => Ok((n, "finalized")),
            Ok(None) => {
                Err("node has neither `safe` nor `finalized` head; refusing to scan".into())
            }
            Err(e) => Err(format!(
                "node has neither `safe` nor `finalized` head ({e}); refusing to scan"
            )),
        }
    }

    /// Receipt of a transaction: `Ok(None)` when the node no longer knows the
    /// transaction (reorged out entirely), `Ok(Some(true))` when it is mined
    /// with status 1 (success), `Ok(Some(false))` when it reverted.
    ///
    /// # Errors
    /// Transport, RPC or malformed-status failures.
    pub(super) async fn transaction_receipt(&self, tx_hash: &str) -> Result<Option<bool>, String> {
        let v = self
            .call("eth_getTransactionReceipt", serde_json::json!([tx_hash]))
            .await?;
        if v.is_null() {
            return Ok(None);
        }
        let status = v
            .get("status")
            .and_then(serde_json::Value::as_str)
            .ok_or("receipt missing status")?;
        Ok(Some(parse_quantity(status)? == 1))
    }

    async fn block_header(&self, number: i64) -> Result<serde_json::Value, String> {
        if number < 0 {
            return Err(format!("negative block number {number}"));
        }
        let v = self
            .call(
                "eth_getBlockByNumber",
                serde_json::json!([format!("0x{number:x}"), false]),
            )
            .await?;
        let got = parse_quantity(
            v.get("number")
                .and_then(serde_json::Value::as_str)
                .ok_or("block missing number")?,
        )?;
        if got != number {
            return Err(format!("rpc returned block {got} instead of {number}"));
        }
        Ok(v)
    }

    pub(super) async fn block_identity(&self, number: i64) -> Result<(String, i64), String> {
        let v = self.block_header(number).await?;
        Self::identity(&v)
    }

    pub(super) async fn linked_block(&self, number: i64) -> Result<(String, i64, String), String> {
        let v = self.block_header(number).await?;
        let (hash, timestamp) = Self::identity(&v)?;
        let parent = super::logs::block_hash(
            v.get("parentHash")
                .and_then(serde_json::Value::as_str)
                .ok_or("block missing parentHash")?,
        )?;
        Ok((hash, timestamp, parent))
    }

    fn identity(v: &serde_json::Value) -> Result<(String, i64), String> {
        let hash = super::logs::block_hash(
            v.get("hash")
                .and_then(serde_json::Value::as_str)
                .ok_or("block missing hash")?,
        )?;
        let ts = parse_quantity(
            v.get("timestamp")
                .and_then(serde_json::Value::as_str)
                .ok_or("block missing timestamp")?,
        )?;
        if ts <= 0 {
            return Err("non-positive block timestamp".into());
        }
        Ok((hash, ts))
    }

    /// Unix timestamp (UTC seconds) of a block.
    ///
    /// # Errors
    /// Transport, RPC or malformed-timestamp failures.
    pub async fn block_timestamp(&self, block_number: i64) -> Result<i64, String> {
        let v = self.block_header(block_number).await?;
        let (_, ts) = Self::identity(&v)?;
        Ok(ts)
    }

    /// Lowest block in `[0, head]` whose timestamp is `>= target_ts`.
    ///
    /// Bounded binary search over the (monotone) block clock: at most
    /// [`MAX_BLOCK_TIME_SEARCH_STEPS`] `eth_getBlockByNumber` probes, so
    /// locating a days-old order costs ~25 calls, never a scan. A head whose own
    /// timestamp is older than `target_ts` means the chain has not reached that
    /// wall-clock time yet; the answer is the head itself — never a block above
    /// the finality head, which would trust unfinalised data.
    ///
    /// # Errors
    /// Transport/RPC failures, malformed timestamps, or a node whose block
    /// timestamps do not converge within the step budget (fail closed: the
    /// caller keeps its cursor and retries).
    pub async fn first_block_at_or_after(&self, head: i64, target_ts: i64) -> Result<i64, String> {
        if head < 0 {
            return Err(format!("negative head block {head}"));
        }
        if self.block_timestamp(head).await? < target_ts {
            return Ok(head);
        }
        let mut low = 0i64;
        let mut high = head;
        let mut steps = 0usize;
        while low < high {
            if steps >= MAX_BLOCK_TIME_SEARCH_STEPS {
                return Err(format!(
                    "block timestamp search over [0, {head}] did not converge"
                ));
            }
            steps += 1;
            let mid = low + (high - low) / 2;
            if self.block_timestamp(mid).await? >= target_ts {
                high = mid;
            } else {
                low = mid + 1;
            }
        }
        Ok(low)
    }

    /// `eth_getLogs` for USDC transfers into `collector` in `[from, to]`.
    ///
    /// Returns the creditable transfers PLUS the `(tx_hash, log_index)`
    /// identity of `removed: true` logs (reorg victims), so the scanner can
    /// cross-check them against already-credited payments.
    ///
    /// Returns `Err` when any returned log is malformed: a log our own filter
    /// selected but that cannot be decoded is exactly what must NOT be
    /// silently skipped (the range would be lost forever). Valid-but-never-
    /// creditable transfers (zero, > `i64`) are skipped terminally.
    ///
    /// # Errors
    /// Transport/RPC failures, malformed logs, a malformed configured
    /// address, or out-of-range block numbers.
    pub async fn transfer_logs(
        &self,
        usdc: &str,
        collector: &str,
        from_block: i64,
        to_block: i64,
        pinned_hash: Option<&str>,
    ) -> Result<(Vec<UsdcTransfer>, Vec<(String, i64)>), String> {
        if from_block < 0 || to_block < from_block {
            return Err(format!(
                "invalid log block range [{from_block}, {to_block}]"
            ));
        }
        // Validate once before building the filter: a truncated collector
        // address would otherwise become a topic that matches nothing, and the
        // checkout would look "empty" instead of broken.
        let collector_topic = format!(
            "0x{:0>64}",
            collector
                .strip_prefix("0x")
                .or_else(|| collector.strip_prefix("0X"))
                .filter(|b| { b.len() == 40 && b.bytes().all(|c| c.is_ascii_hexdigit()) })
                .ok_or("configured collector_address is not a 20-byte hex address")?
                .to_lowercase()
        );
        let mut filter = serde_json::json!({
            "address": usdc,
            "fromBlock": format!("0x{from_block:x}"),
            "toBlock": format!("0x{to_block:x}"),
            "topics": [TRANSFER_TOPIC, null, collector_topic],
        });
        if let Some(hash) = pinned_hash {
            filter
                .as_object_mut()
                .ok_or("invalid log filter")?
                .remove("fromBlock");
            filter
                .as_object_mut()
                .ok_or("invalid log filter")?
                .remove("toBlock");
            filter["blockHash"] = serde_json::json!(hash);
        }
        let v = self
            .call("eth_getLogs", serde_json::json!([filter]))
            .await?;
        let logs = v.as_array().ok_or("eth_getLogs result is not an array")?;
        let mut out = Vec::with_capacity(logs.len());
        let mut removed: Vec<(String, i64)> = Vec::new();
        for log in logs {
            match decode_log(log, usdc, collector, from_block, to_block) {
                Ok(DecodedLog::Transfer(t)) => out.push(t),
                Ok(DecodedLog::Removed(tx_hash, log_index)) => {
                    if let (Some(tx_hash), Some(log_index)) = (tx_hash, log_index) {
                        removed.push((tx_hash, log_index));
                    }
                }
                Ok(DecodedLog::Ignored(reason)) => {
                    // Terminal: never credit, never retry, never wedge the
                    // cursor. Debug, not warn: a dust attacker controls this.
                    tracing::debug!(reason, "credits watcher: transfer ignored");
                }
                Err(reason) => {
                    tracing::error!(
                        from_block,
                        to_block,
                        "credits watcher: malformed log in range; cursor held"
                    );
                    return Err(format!(
                        "malformed log in [{from_block}, {to_block}]: {reason}"
                    ));
                }
            }
        }
        Ok((out, removed))
    }
}
