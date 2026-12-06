use openproxy_types::config::CreditsConfig;
use std::collections::HashSet;
use std::time::{Duration, Instant};

/// Ordered endpoints with independent cooldowns. A caller keeps a single
/// `BaseRpc` for an entire read and may switch only before applying that read.
pub(super) struct RpcPool {
    endpoints: Vec<Endpoint>,
}

struct Endpoint {
    url: String,
    canonical_url: String,
    chunk: i64,
    max_chunk: i64,
    failures: u32,
    retry_at: Option<Instant>,
}

/// Canonical URL key for endpoint deduplication and peer-independence checks:
/// lowercases scheme and host, omits default ports (`:443` for `https`, `:80`
/// for `http`), and strips trailing `/` from the path while preserving path
/// and query case.
pub(super) fn canonical_url_key(raw: &str) -> String {
    let trimmed = raw.trim();
    let Some((scheme_raw, rest)) = trimmed.split_once("://") else {
        return trimmed.trim_end_matches('/').to_ascii_lowercase();
    };
    let scheme = scheme_raw.to_ascii_lowercase();
    let split_at = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, suffix) = rest.split_at(split_at);
    let (userinfo, hostport) = match authority.rsplit_once('@') {
        Some((user, hp)) => (Some(user), hp),
        None => (None, authority),
    };
    let (host_raw, port_opt) = if let Some(after_bracket) = hostport.strip_prefix('[') {
        match after_bracket.split_once(']') {
            Some((ipv6, remainder)) => {
                let port = remainder.strip_prefix(':').filter(|p| !p.is_empty());
                (format!("[{ipv6}]"), port)
            }
            None => (hostport.to_string(), None),
        }
    } else if let Some((h, p)) = hostport.rsplit_once(':')
        && !h.contains(':')
        && p.bytes().all(|b| b.is_ascii_digit())
        && !p.is_empty()
    {
        (h.to_string(), Some(p))
    } else {
        (hostport.to_string(), None)
    };
    let host = host_raw.to_ascii_lowercase();
    let keep_port = port_opt.filter(|&port| {
        !((scheme == "https" && port == "443") || (scheme == "http" && port == "80"))
    });

    let suffix_split = suffix.find(['?', '#']).unwrap_or(suffix.len());
    let (path, query_or_frag) = suffix.split_at(suffix_split);
    let clean_path = path.trim_end_matches('/');

    let mut out = String::with_capacity(trimmed.len());
    out.push_str(&scheme);
    out.push_str("://");
    if let Some(user) = userinfo {
        out.push_str(user);
        out.push('@');
    }
    out.push_str(&host);
    if let Some(port) = keep_port {
        out.push(':');
        out.push_str(port);
    }
    out.push_str(clean_path);
    out.push_str(query_or_frag);
    out
}

impl RpcPool {
    pub(super) fn new(config: &CreditsConfig) -> Self {
        let mut seen = HashSet::new();
        let mut endpoints = Vec::new();
        for (raw_url, max_chunk) in std::iter::once((&config.rpc_url, config.max_block_chunk))
            .chain(
                config
                    .rpc_fallbacks
                    .iter()
                    .map(|rpc| (&rpc.url, rpc.max_block_chunk)),
            )
        {
            let trimmed = raw_url.trim();
            if trimmed.is_empty() {
                continue;
            }
            let canonical_url = canonical_url_key(trimmed);
            if !seen.insert(canonical_url.clone()) {
                continue;
            }
            let cap = i64::from(max_chunk.max(1));
            endpoints.push(Endpoint {
                url: trimmed.to_string(),
                canonical_url,
                chunk: cap,
                max_chunk: cap,
                failures: 0,
                retry_at: None,
            });
        }
        Self { endpoints }
    }

    pub(super) fn len(&self) -> usize {
        self.endpoints.len()
    }

    pub(super) fn canonical_url(&self, index: usize) -> Option<&str> {
        self.endpoints.get(index).map(|e| e.canonical_url.as_str())
    }

    pub(super) fn ready(&self, index: usize) -> Option<(String, i64)> {
        self.ready_at(index, Instant::now())
    }

    pub(super) fn ready_at(&self, index: usize, now: Instant) -> Option<(String, i64)> {
        let e = self.endpoints.get(index)?;
        if e.retry_at.is_some_and(|at| at > now) {
            return None;
        }
        Some((e.url.clone(), e.chunk))
    }

    pub(super) fn limit_chunk(&mut self, index: usize, chunk: i64) {
        if let Some(e) = self.endpoints.get_mut(index) {
            e.chunk = e.chunk.min(chunk.max(1));
        }
    }

    pub(super) fn failed(&mut self, index: usize) {
        self.failed_at(index, Instant::now());
    }

    pub(super) fn failed_at(&mut self, index: usize, now: Instant) {
        let Some(e) = self.endpoints.get_mut(index) else {
            return;
        };
        e.failures = e.failures.saturating_add(1);
        let shift = e.failures.saturating_sub(1).min(5);
        let delay = Duration::from_secs(15u64.saturating_mul(1u64 << shift).min(300));
        e.retry_at = Some(now + delay);
        tracing::warn!(
            rpc_index = index,
            cooldown_secs = delay.as_secs(),
            "checkout RPC endpoint cooling down"
        );
    }

    pub(super) fn succeeded(&mut self, index: usize) {
        if let Some(e) = self.endpoints.get_mut(index) {
            e.failures = 0;
            e.retry_at = None;
            e.chunk = e.chunk.saturating_mul(2).min(e.max_chunk);
        }
    }
}

/// Only classified `eth_getLogs` limits can be improved by shrinking.
pub(super) fn is_log_range_limit(error: &str) -> bool {
    matches!(
        error,
        "rpc eth_getLogs HTTP 413" | "rpc eth_getLogs explicit range limit"
    )
}

/// Inspect provider text, but never propagate it into errors or logs.
pub(super) fn is_provider_log_range_limit(error: &serde_json::Value) -> bool {
    let e = error
        .get("message")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    if error.get("code").and_then(serde_json::Value::as_i64) == Some(429)
        || ["rate limit", "too many requests", "compute units", "quota"]
            .iter()
            .any(|term| e.contains(term))
    {
        return false;
    }
    [
        "block range",
        "query returned more than",
        "too many results",
        "response size exceeded",
        "log response size",
    ]
    .iter()
    .any(|term| e.contains(term))
}

#[cfg(test)]
#[path = "../../../tests/unit/background__credits_watcher__rpc_pool.rs"]
mod tests;
