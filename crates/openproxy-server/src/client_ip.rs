//! Real client IP resolution for requests behind reverse proxies.
//!
//! When openproxy runs behind a reverse proxy (such as Nginx, HAProxy, or Envoy),
//! the raw TCP socket address (`ConnectInfo`) sees only the proxy's IP (typically
//! loopback `127.0.0.1` or a private gateway).
//!
//! To prevent IP spoofing, proxy forwarding headers (`X-Forwarded-For`,
//! RFC 7239 `Forwarded`, and `X-Real-IP`) are ONLY inspected when the
//! immediate TCP peer address is a trusted proxy. Loopback is NOT trusted
//! by default: an operator who runs openproxy behind a reverse proxy on the
//! same host must list the proxy's IP in `server.trusted_proxies` (see
//! [`is_trusted_proxy`]).
//!
//! Header precedence is spoof-resistance-ordered (audit H-4): the
//! rightmost-untrusted `X-Forwarded-For` / `Forwarded` entry wins over
//! `X-Real-IP`, because nginx only overwrites `X-Real-IP` when explicitly
//! configured with `proxy_set_header X-Real-IP $remote_addr;` — otherwise it
//! forwards the client-supplied value verbatim, which made per-IP rate
//! limits, the admin-auth throttle and audit logs attacker-choosable.

use axum::http::HeaderMap;
use std::net::{IpAddr, SocketAddr};

/// Check if an IP address belongs to a CIDR range (e.g. `10.0.0.0/8`, `172.16.0.0/12`)
/// or matches an exact IP string.
pub fn is_ip_in_cidr(ip: IpAddr, cidr: &str) -> bool {
    let cidr = cidr.trim();
    let Some((net_str, prefix_str)) = cidr.split_once('/') else {
        return cidr.parse::<IpAddr>() == Ok(ip);
    };

    let Ok(prefix_len) = prefix_str.parse::<u8>() else {
        return false;
    };

    match (ip, net_str.parse::<IpAddr>()) {
        (IpAddr::V4(ip4), Ok(IpAddr::V4(net4))) if prefix_len <= 32 => {
            let mask = if prefix_len == 0 {
                0
            } else {
                !0u32 << (32 - prefix_len)
            };
            (u32::from(ip4) & mask) == (u32::from(net4) & mask)
        }
        (IpAddr::V6(ip6), Ok(IpAddr::V6(net6))) if prefix_len <= 128 => {
            let mask = if prefix_len == 0 {
                0
            } else {
                !0u128 << (128 - prefix_len)
            };
            (u128::from(ip6) & mask) == (u128::from(net6) & mask)
        }
        _ => false,
    }
}

/// Check if a peer IP address is trusted to forward client IP headers.
///
/// Security: loopback addresses (`127.0.0.0/8` and `::1`) are NOT trusted
/// by default. An operator who runs openproxy behind a reverse proxy on
/// the same host (the common nginx-on-127.0.0.1 deployment) MUST list the
/// proxy's IP in `server.trusted_proxies` (e.g. `["127.0.0.1", "::1"]`).
/// This closes the per-IP rate-limit / admin-auth-throttle bypass in which
/// any local user could spoof `X-Forwarded-For` / `X-Real-IP` and evade
/// per-IP buckets.
pub fn is_trusted_proxy(ip: IpAddr, trusted_proxies: &[String]) -> bool {
    trusted_proxies.iter().any(|entry| is_ip_in_cidr(ip, entry))
}

/// Parse an IP string which may be a bare IP (`192.0.2.1`), bracketed IPv6
/// (`[2001:db8::1]`), or include a port (`192.0.2.1:8080`, `[2001:db8::1]:443`).
pub fn parse_ip_or_bracketed(val: &str) -> Option<IpAddr> {
    let val = val.trim().trim_matches('"');
    if val.is_empty() {
        return None;
    }
    // Bracketed IPv6: [2001:db8::1] or [2001:db8::1]:8080
    if let Some(rest) = val.strip_prefix('[')
        && let Some((ipv6_str, _)) = rest.split_once(']')
    {
        return ipv6_str.parse::<IpAddr>().ok();
    }
    // SocketAddr: e.g. 192.0.2.1:8080
    if let Ok(socket) = val.parse::<SocketAddr>() {
        return Some(socket.ip());
    }
    // Bare IpAddr
    val.parse::<IpAddr>().ok()
}

/// Resolve the real client IP address from request headers and TCP peer address.
///
/// If `peer_addr` is trusted (in `trusted_proxies`):
/// 1. **Rightmost-untrusted** IP in `X-Forwarded-For`: each proxy appends
///    the address it received the request from, so the rightmost entry NOT
///    belonging to a trusted proxy is the client. The leftmost entry is
///    fully client-controlled and must never be used (OP-08: spoofing of
///    audit-log IPs and per-IP rate-limit buckets).
/// 2. Last `for=` entry in RFC 7239 `Forwarded` (same rightmost logic).
/// 3. `X-Real-IP` — ONLY as a fallback when no proxy-appended chain exists.
///    Security (audit H-4): `X-Real-IP` must not take precedence over the
///    XFF/Forwarded chains. nginx forwards a client-supplied `X-Real-IP`
///    verbatim unless the operator explicitly configures
///    `proxy_set_header X-Real-IP $remote_addr;`, so trusting it first let a
///    client behind a trusted proxy choose its own IP for per-IP rate
///    limits, the admin-auth throttle and audit logs.
/// 4. Fallback: `peer_addr` IP.
///
/// If `peer_addr` is not trusted, returns `peer_addr` IP directly (anti-spoofing).
pub fn resolve_client_ip(
    headers: &HeaderMap,
    peer_addr: Option<&SocketAddr>,
    trusted_proxies: &[String],
) -> Option<IpAddr> {
    let peer_ip = peer_addr.map(|a| a.ip());
    let is_trusted = peer_ip.is_some_and(|ip| is_trusted_proxy(ip, trusted_proxies));

    if is_trusted {
        // 1. X-Forwarded-For, rightmost-untrusted (see doc comment): the
        //    spoof-resistant source, because the trusted proxy appends the
        //    real peer to this chain.
        let xff_entries: Vec<Option<IpAddr>> = headers
            .get_all("x-forwarded-for")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(','))
            .map(parse_ip_or_bracketed)
            .collect();
        if !xff_entries.is_empty()
            && let Some(ip) = rightmost_untrusted(&xff_entries, trusted_proxies)
        {
            return Some(ip);
        }

        // 2. RFC 7239 Forwarded: for=192.0.2.60;proto=http;by=203.0.113.43 —
        //    multiple headers and comma-separated sections may each carry a for=;
        //    the rightmost non-trusted one wins, mirroring XFF semantics.
        let fwd_entries: Vec<Option<IpAddr>> = headers
            .get_all("forwarded")
            .iter()
            .filter_map(|v| v.to_str().ok())
            .flat_map(|v| v.split(','))
            .filter_map(|section| {
                section.split(';').find_map(|part| {
                    let trimmed = part.trim();
                    if trimmed
                        .as_bytes()
                        .get(..4)
                        .is_some_and(|p| p.eq_ignore_ascii_case(b"for="))
                    {
                        parse_ip_or_bracketed(&trimmed[4..])
                    } else {
                        None
                    }
                })
            })
            .map(Some)
            .collect();
        if !fwd_entries.is_empty()
            && let Some(ip) = rightmost_untrusted(&fwd_entries, trusted_proxies)
        {
            return Some(ip);
        }

        // 3. X-Real-IP — fallback only (audit H-4: must not override the
        //    proxy-appended chains above; see the module docs).
        if let Some(real_ip) = headers
            .get("x-real-ip")
            .and_then(|v| v.to_str().ok())
            .and_then(parse_ip_or_bracketed)
        {
            return Some(real_ip);
        }
    }

    peer_ip
}

/// Walk `entries` right-to-left and return the first address that is NOT a
/// trusted proxy; `None` when every entry is trusted or nothing parses.
fn rightmost_untrusted(entries: &[Option<IpAddr>], trusted_proxies: &[String]) -> Option<IpAddr> {
    entries
        .iter()
        .rev()
        .find_map(|entry| entry.filter(|ip| !is_trusted_proxy(*ip, trusted_proxies)))
}

#[cfg(test)]
#[path = "../tests/unit/client_ip.rs"]
mod tests;
