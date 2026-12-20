//! On-chain USDC credit top-up configuration (Base L2).

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

fn redact_url<S>(url: &str, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    if url.is_empty() {
        serializer.serialize_str("")
    } else {
        serializer.serialize_str("[REDACTED]")
    }
}

/// One ordered backup endpoint for the Base checkout watcher.
#[derive(Clone, Serialize, Deserialize)]
pub struct CreditsRpcFallback {
    #[serde(serialize_with = "redact_url")]
    pub url: String,
    #[serde(default = "default_max_block_chunk")]
    pub max_block_chunk: u32,
}

impl std::fmt::Debug for CreditsRpcFallback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreditsRpcFallback")
            .field("url", &"[REDACTED]")
            .field("max_block_chunk", &self.max_block_chunk)
            .finish()
    }
}

/// Single-address USDC top-up funnel (Base L2).
#[derive(Clone, Serialize, Deserialize)]
pub struct CreditsConfig {
    /// JSON-RPC endpoint of a Base node used to watch incoming transfers.
    #[serde(serialize_with = "redact_url")]
    pub rpc_url: String,
    #[serde(default)]
    pub rpc_fallbacks: Vec<CreditsRpcFallback>,
    /// USDC token contract on Base (`0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913`).
    pub usdc_address: String,
    /// The single collector address every top-up is sent to (the funnel).
    pub collector_address: String,
    /// ERC-20 Transfer senders to exclude from automatic checkout credits.
    #[serde(default)]
    pub ignored_transfer_senders: Vec<String>,
    /// Payment window of an order, in minutes (TipRouter-style: 15).
    #[serde(default = "default_payment_window_minutes")]
    pub payment_window_minutes: u32,
    /// Watcher poll interval in seconds.
    #[serde(default = "default_scan_interval_secs")]
    pub scan_interval_secs: u64,
    /// Allowed balance lifetimes for a top-up, in days.
    #[serde(default = "default_ttl_days")]
    pub ttl_days: Vec<u32>,
    /// EVM chain id of the network the collector lives on (Base = 8453).
    #[serde(default = "default_chain_id")]
    pub chain_id: u64,
    /// Largest block span a single `eth_getLogs` call may ask for. Public
    /// providers cap this (Base's blastapi endpoint rejects anything above 10
    /// blocks), and a range the node refuses means the watcher never advances
    /// its cursor. Lower it to the node's limit, never above it.
    #[serde(default = "default_max_block_chunk")]
    pub max_block_chunk: u32,
    /// How far a received transfer may sit from an order's quoted amount and
    /// still pay it, in micro-USDC. Defaults to zero (exact match only).
    /// Nonzero tolerance is an explicit opt-in and should not be used with
    /// a collector address shared with services unrelated to checkout.
    #[serde(default = "default_payment_tolerance_units")]
    pub payment_tolerance_units: i64,
    /// Checkout admission control (root fix for the jitter-space exhaustion
    /// DoS): maximum order creations (`POST /v1/credits/order` and
    /// `POST /v1/credits/me/plan`) per client IP inside
    /// `checkout_order_window_secs`. Each order reserves a unique live
    /// amount for its whole window + confirmation grace, and there are only
    /// 10 000 jitter slots per base price, so unbounded free creation lets
    /// one origin close the sales funnel of a price (~10k orders, reproduced)
    /// and squat the amount space. The default caps one IP at 30 orders per
    /// 10 minutes (≈ 75 live orders in steady state — 0.75% of a price's
    /// slot space).
    #[serde(default = "default_checkout_order_creations_per_ip")]
    pub checkout_order_creations_per_ip: u32,
    /// Window for [`CreditsConfig::checkout_order_creations_per_ip`], in
    /// seconds.
    #[serde(default = "default_checkout_order_window_secs")]
    pub checkout_order_window_secs: u64,
    /// Checkout admission control for the read/reveal surface
    /// (`GET /v1/credits/order/{code}`, `reveal`, `ack`, `me/plan` GET,
    /// `me/rotate`): maximum requests per client IP per minute. The default
    /// (240) leaves the polling UI (one poll per 5 s = 12/min) two orders of
    /// magnitude of headroom while bounding receipt brute-force attempts.
    #[serde(default = "default_checkout_poll_per_ip_per_min")]
    pub checkout_poll_per_ip_per_min: u32,
}

impl std::fmt::Debug for CreditsConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreditsConfig")
            .field("rpc_url", &"[REDACTED]")
            .field("rpc_fallback_count", &self.rpc_fallbacks.len())
            .field("usdc_address", &self.usdc_address)
            .field("collector_address", &self.collector_address)
            .field("ignored_transfer_senders", &self.ignored_transfer_senders)
            .field("payment_window_minutes", &self.payment_window_minutes)
            .field("scan_interval_secs", &self.scan_interval_secs)
            .field("ttl_days", &self.ttl_days)
            .field("chain_id", &self.chain_id)
            .field("max_block_chunk", &self.max_block_chunk)
            .field("payment_tolerance_units", &self.payment_tolerance_units)
            .field(
                "checkout_order_creations_per_ip",
                &self.checkout_order_creations_per_ip,
            )
            .field(
                "checkout_order_window_secs",
                &self.checkout_order_window_secs,
            )
            .field(
                "checkout_poll_per_ip_per_min",
                &self.checkout_poll_per_ip_per_min,
            )
            .finish()
    }
}

/// Upper bound for [`CreditsConfig::payment_tolerance_units`] (µUSDC). The
/// tolerance is an exchange-fee allowance, not a discount policy: a value in
/// the millions would let one near-worthless transfer pay any live order, so
/// a typo this large must fail the load instead of silently repricing every
/// plan at "whatever arrived".
pub const MAX_PAYMENT_TOLERANCE_UNITS: i64 = 10_000_000;

/// Upper bound for [`CreditsConfig::max_block_chunk`]. Public providers
/// reject ranges above a few thousand blocks (some cap at 10), so a runaway
/// value only ever produces `eth_getLogs` errors; it is a misconfiguration,
/// not a throughput knob.
pub const MAX_BLOCK_CHUNK: u32 = 10_000;

/// `true` for a canonical 20-byte EVM address (`0x` + 40 hex characters).
fn is_evm_address(s: &str) -> bool {
    let Some(body) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) else {
        return false;
    };
    body.len() == 40
        && body.bytes().all(|b| b.is_ascii_hexdigit())
        && !body.bytes().all(|b| b == b'0')
}

/// Computes an RFC 3986 canonical comparison key for an absolute HTTP(S) RPC URL:
/// lowercases scheme and host, omits default ports (`:443` for `https`, `:80` for `http`),
/// strips trailing `/` from the path, and preserves the query string if present.
///
/// Returns `None` if `url` is not a valid absolute HTTP(S) URI without userinfo,
/// fragments, backslashes, or whitespace.
#[must_use]
fn is_loopback_host(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    let bare = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    bare.parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

pub fn canonical_rpc_url_key(url: &str) -> Option<String> {
    if url.contains(['#', '\\']) || url.chars().any(char::is_whitespace) {
        return None;
    }
    let uri = url.parse::<http::Uri>().ok()?;
    let scheme = uri.scheme_str()?.to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https") {
        return None;
    }
    let authority = uri.authority()?;
    if authority.as_str().contains('@') {
        return None;
    }
    let raw_host = authority.host();
    if raw_host.is_empty() {
        return None;
    }
    if authority.as_str() != raw_host && authority.port_u16().is_none_or(|port| port == 0) {
        return None;
    }
    let host = raw_host.to_ascii_lowercase();
    if scheme == "http" && !is_loopback_host(&host) {
        return None;
    }
    let port_suffix = match (scheme.as_str(), authority.port_u16()) {
        ("https", Some(443)) | ("http", Some(80)) | (_, None) => String::new(),
        (_, Some(port)) => format!(":{port}"),
    };
    let path = uri.path().trim_end_matches('/');
    let mut canonical = format!("{scheme}://{host}{port_suffix}{path}");
    if let Some(query) = uri.query() {
        canonical.push('?');
        canonical.push_str(query);
    }
    Some(canonical)
}

impl CreditsConfig {
    /// Money-path sanity (audit round 2, V-02/A4-07): these numbers feed the
    /// payment matcher and the chain scanner directly. An out-of-range value
    /// must fail the configuration load — the old code accepted anything and
    /// the failure surfaced later as a silently repriced plan (a giant
    /// tolerance matches any short payment to any live order) or a watcher
    /// that never advances its cursor (a chunk the node always rejects).
    ///
    /// The RPC endpoints are checked syntactically here: loopback HTTP is
    /// legitimate in tests and local deployments, so transport security stays
    /// an operational requirement rather than a load-time hard failure.
    ///
    /// # Errors
    /// Returns a human-readable message naming the offending field.
    pub fn validate(&self) -> Result<(), String> {
        let Some(primary_key) = canonical_rpc_url_key(&self.rpc_url) else {
            return Err(
                "credits.rpc_url must be an absolute HTTPS URI (or loopback HTTP) with a host"
                    .into(),
            );
        };
        if self.rpc_fallbacks.len() > 8 {
            return Err("credits.rpc_fallbacks accepts at most 8 entries".into());
        }
        let mut seen_rpc_keys = HashSet::with_capacity(self.rpc_fallbacks.len() + 1);
        seen_rpc_keys.insert(primary_key);
        for (i, rpc) in self.rpc_fallbacks.iter().enumerate() {
            let Some(fallback_key) = canonical_rpc_url_key(&rpc.url) else {
                return Err(format!(
                    "credits.rpc_fallbacks[{i}].url is invalid or duplicated"
                ));
            };
            if !seen_rpc_keys.insert(fallback_key) {
                return Err(format!(
                    "credits.rpc_fallbacks[{i}].url is invalid or duplicated"
                ));
            }
            if !(1..=MAX_BLOCK_CHUNK).contains(&rpc.max_block_chunk) {
                return Err(format!(
                    "credits.rpc_fallbacks[{i}].max_block_chunk is out of range"
                ));
            }
        }
        if !is_evm_address(&self.usdc_address) {
            return Err(format!(
                "credits.usdc_address must be a 20-byte hex address, got {:?}",
                self.usdc_address
            ));
        }
        if !is_evm_address(&self.collector_address) {
            return Err(format!(
                "credits.collector_address must be a 20-byte hex address, got {:?}",
                self.collector_address
            ));
        }
        if self.ignored_transfer_senders.len() > 64 {
            return Err("credits.ignored_transfer_senders accepts at most 64 entries".into());
        }
        let mut seen_senders = HashSet::with_capacity(self.ignored_transfer_senders.len());
        for (index, sender) in self.ignored_transfer_senders.iter().enumerate() {
            if !is_evm_address(sender) {
                return Err(format!(
                    "credits.ignored_transfer_senders[{index}] must be a nonzero 20-byte hex address"
                ));
            }
            if !seen_senders.insert(sender.to_ascii_lowercase()) {
                return Err(format!(
                    "credits.ignored_transfer_senders[{index}] is duplicated"
                ));
            }
        }
        if self.chain_id == 0 {
            return Err("credits.chain_id must be a real EVM chain id (got 0)".into());
        }
        if self.payment_window_minutes == 0 || self.payment_window_minutes > 1_440 {
            return Err(format!(
                "credits.payment_window_minutes must be 1..=1440, got {}",
                self.payment_window_minutes
            ));
        }
        if !(1..=3_600).contains(&self.scan_interval_secs) {
            return Err(format!(
                "credits.scan_interval_secs must be 1..=3600, got {}",
                self.scan_interval_secs
            ));
        }
        if self.ttl_days.is_empty() {
            return Err("credits.ttl_days must not be empty".into());
        }
        for (index, &days) in self.ttl_days.iter().enumerate() {
            if !(1..=36_500).contains(&days) {
                return Err(format!(
                    "credits.ttl_days[{index}] must be 1..=36500, got {days}"
                ));
            }
        }
        if self.max_block_chunk == 0 || self.max_block_chunk > MAX_BLOCK_CHUNK {
            return Err(format!(
                "credits.max_block_chunk must be 1..={MAX_BLOCK_CHUNK} blocks, got {}",
                self.max_block_chunk
            ));
        }
        if !(0..=MAX_PAYMENT_TOLERANCE_UNITS).contains(&self.payment_tolerance_units) {
            return Err(format!(
                "credits.payment_tolerance_units must be 0..={MAX_PAYMENT_TOLERANCE_UNITS} \
                 (µUSDC), got {}",
                self.payment_tolerance_units
            ));
        }
        if self.checkout_order_creations_per_ip == 0 {
            return Err("credits.checkout_order_creations_per_ip must be at least 1".into());
        }
        if !(1..=86_400).contains(&self.checkout_order_window_secs) {
            return Err(format!(
                "credits.checkout_order_window_secs must be 1..=86400, got {}",
                self.checkout_order_window_secs
            ));
        }
        if self.checkout_poll_per_ip_per_min == 0 {
            return Err("credits.checkout_poll_per_ip_per_min must be at least 1".into());
        }
        Ok(())
    }
}

fn default_max_block_chunk() -> u32 {
    500
}

fn default_checkout_order_creations_per_ip() -> u32 {
    30
}

fn default_checkout_order_window_secs() -> u64 {
    600
}

fn default_checkout_poll_per_ip_per_min() -> u32 {
    240
}

fn default_payment_tolerance_units() -> i64 {
    0
}

fn default_chain_id() -> u64 {
    8453
}

fn default_payment_window_minutes() -> u32 {
    15
}
fn default_scan_interval_secs() -> u64 {
    5
}
fn default_ttl_days() -> Vec<u32> {
    vec![7, 15, 30]
}
