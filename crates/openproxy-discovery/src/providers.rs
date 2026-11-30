//! Provider registry CRUD, domain utilities, and favicon fetching for discovery.

use std::net::IpAddr;

use crate::error::Result;
use crate::ids::ProviderId;
pub use openproxy_db::providers::*;
pub use openproxy_types::providers::*;

pub use crate::seed::{builtin_provider_ids, is_builtin};

/// Extract clean, validated domain/host from a `base_url` string.
///
/// Rejects non-http(s) schemes, userinfo (`@`), query/fragment injection,
/// control/whitespace characters, invalid ports, and malformed hostnames.
pub fn extract_domain(base_url: &str) -> Option<String> {
    let trimmed = base_url.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    let stripped = if let Some((scheme, rest)) = trimmed.split_once("://") {
        if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
            return None;
        }
        rest
    } else {
        trimmed
    };
    let authority = stripped
        .split(['/', '?', '#'])
        .next()
        .unwrap_or_default()
        .trim();
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let host = if authority.starts_with('[') {
        let close = authority.find(']')?;
        let after = &authority[close + 1..];
        if !after.is_empty() {
            let port_str = after.strip_prefix(':')?;
            if port_str.parse::<u16>().is_err() {
                return None;
            }
        }
        &authority[..=close]
    } else if let Some((h, port_str)) = authority.split_once(':') {
        if port_str.parse::<u16>().is_err() {
            return None;
        }
        h
    } else {
        authority
    };
    openproxy_types::proxy_endpoint::canonical_host(host)
}

/// Returns true if the host is a loopback, local, unspecified, multicast, or private/reserved address.
pub fn is_loopback_or_private_host(host: &str) -> bool {
    let host = host.trim().trim_start_matches('[').trim_end_matches(']');
    if host.is_empty()
        || host.eq_ignore_ascii_case("localhost")
        || host.rsplit_once('.').is_some_and(|(_, tld)| {
            tld.eq_ignore_ascii_case("local") || tld.eq_ignore_ascii_case("localhost")
        })
    {
        return true;
    }
    if let Ok(ip) = host.parse::<IpAddr>() {
        let canonical = ip.to_canonical();
        return openproxy_adapters::upstream::is_private_or_reserved(&canonical)
            || canonical.is_multicast();
    }
    false
}

fn is_compound_tld(second_to_last: &str, last: &str) -> bool {
    matches!(second_to_last, "co" | "com" | "org" | "net" | "gov" | "edu") && last.len() == 2
}

/// Extract apex/root domain from host (e.g. "api.fireworks.ai" -> "fireworks.ai").
pub fn extract_apex_domain(host: &str) -> String {
    if host.parse::<IpAddr>().is_ok() {
        return host.to_string();
    }
    let parts: Vec<&str> = host.split('.').collect();
    if parts.len() <= 2 {
        return host.to_string();
    }
    let second_to_last = parts[parts.len() - 2];
    let last = parts[parts.len() - 1];
    if is_compound_tld(second_to_last, last) && parts.len() >= 3 {
        parts[parts.len() - 3..].join(".")
    } else {
        parts[parts.len() - 2..].join(".")
    }
}

/// Maximum allowed favicon size (64 KiB) to prevent memory bloat and DoS.
pub const MAX_FAVICON_BYTES: usize = 64 * 1024;

/// Inspects binary bytes and returns the detected image MIME type if valid.
/// Rejects non-images, HTML documents, and payloads exceeding 64 KiB.
pub fn validate_favicon_bytes(bytes: &[u8]) -> Option<&'static str> {
    if bytes.is_empty() || bytes.len() > MAX_FAVICON_BYTES {
        return None;
    }

    // Reject HTML documents (case-insensitive check on ASCII prefix)
    let check_len = bytes.len().min(128);
    let prefix = &bytes[..check_len];
    if prefix
        .windows(9)
        .any(|w| w.eq_ignore_ascii_case(b"<!doctype"))
        || prefix.windows(5).any(|w| w.eq_ignore_ascii_case(b"<html"))
        || prefix
            .windows(9)
            .any(|w| w.eq_ignore_ascii_case(b"text/html"))
    {
        return None;
    }

    // Magic byte checks:
    // PNG: \x89PNG
    if bytes.starts_with(b"\x89PNG") {
        return Some("image/png");
    }

    // ICO: 00 00 01 00 (icon) or 00 00 02 00 (cursor)
    if bytes.starts_with(b"\x00\x00\x01\x00") || bytes.starts_with(b"\x00\x00\x02\x00") {
        return Some("image/x-icon");
    }

    // GIF: GIF8
    if bytes.starts_with(b"GIF8") {
        return Some("image/gif");
    }

    // JPEG: \xff\xd8\xff
    if bytes.starts_with(b"\xff\xd8\xff") {
        return Some("image/jpeg");
    }

    // WEBP: RIFF....WEBP
    if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }

    None
}

/// Fetch raw favicon bytes and detected MIME type from multiple fallback sources.
pub async fn fetch_favicon_raw(
    base_url: &str,
    upstream_client: &std::sync::Arc<openproxy_adapters::upstream::UpstreamClient>,
) -> Option<(&'static str, Vec<u8>)> {
    let host = extract_domain(base_url)?;
    if is_loopback_or_private_host(&host) {
        return None;
    }
    let apex = extract_apex_domain(&host);

    let mut domains = vec![host.clone()];
    if apex != host {
        domains.push(apex);
    }

    async fn try_fetch_raw(
        upstream_client: &std::sync::Arc<openproxy_adapters::upstream::UpstreamClient>,
        url: &str,
    ) -> Option<(&'static str, Vec<u8>)> {
        use openproxy_adapters::upstream::{CancellationToken, TimeoutProfile, UpstreamRequest};
        let mut req = UpstreamRequest::get(url);
        req.allow_loopback = false;
        let mut resp = upstream_client
            .call(
                req,
                TimeoutProfile::ModelDiscovery,
                CancellationToken::new(),
            )
            .await
            .ok()?;
        if !resp.status.is_success() {
            return None;
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = resp.body.next_chunk().await.ok()? {
            if chunk.len() > MAX_FAVICON_BYTES.saturating_sub(bytes.len()) {
                return None;
            }
            bytes.extend_from_slice(&chunk);
        }
        let mime = validate_favicon_bytes(&bytes)?;
        Some((mime, bytes))
    }

    for domain in domains {
        let encoded_domain = openproxy_types::proxy_endpoint::encode_userinfo(&domain);
        if let Some(res) = try_fetch_raw(
            upstream_client,
            &format!("https://www.google.com/s2/favicons?domain={encoded_domain}&sz=64"),
        )
        .await
        {
            return Some(res);
        }

        if let Some(res) = try_fetch_raw(
            upstream_client,
            &format!("https://icons.duckduckgo.com/ip3/{encoded_domain}.ico"),
        )
        .await
        {
            return Some(res);
        }

        let direct_host = if domain.parse::<std::net::Ipv6Addr>().is_ok() {
            format!("[{domain}]")
        } else {
            domain.clone()
        };
        if let Some(res) = try_fetch_raw(
            upstream_client,
            &format!("https://{direct_host}/favicon.ico"),
        )
        .await
        {
            return Some(res);
        }
    }

    None
}

/// Fetch the favicon for a provider from multiple fallback sources
/// as a data URI (`data:image/png;base64,...`).
pub async fn fetch_favicon_data_uri(
    base_url: &str,
    upstream_client: &std::sync::Arc<openproxy_adapters::upstream::UpstreamClient>,
) -> Option<String> {
    let (mime, bytes) = fetch_favicon_raw(base_url, upstream_client).await?;
    use base64::Engine;
    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
    Some(format!("data:{mime};base64,{b64}"))
}

/// Fetch the favicon for a provider and store binary bytes directly in the database.
pub async fn fetch_and_cache_favicon(
    db_pool: &std::sync::Arc<openproxy_db::conn::DbPool>,
    id: &ProviderId,
    base_url: &str,
    upstream_client: &std::sync::Arc<openproxy_adapters::upstream::UpstreamClient>,
) -> Result<()> {
    if let Some((mime, bytes)) = fetch_favicon_raw(base_url, upstream_client).await {
        let pool = std::sync::Arc::clone(db_pool);
        let id_clone = id.clone();
        tokio::task::spawn_blocking(move || {
            let conn = pool.writer();
            set_provider_favicon(&conn, id_clone.as_str(), mime, &bytes)
        })
        .await
        .map_err(|e| openproxy_types::error::CoreError::Internal(format!("join error: {e}")))??;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_domain_rejects_injection_and_malformed_inputs() {
        assert_eq!(
            extract_domain("https://api.openai.com/v1"),
            Some("api.openai.com".to_string())
        );
        assert_eq!(
            extract_domain("http://127.0.0.1:8787/v1"),
            Some("127.0.0.1".to_string())
        );
        assert_eq!(
            extract_domain("http://[::1]:8080/v1"),
            Some("::1".to_string())
        );
        assert_eq!(
            extract_domain("localhost:3000"),
            Some("localhost".to_string())
        );
        // Reject userinfo (@), query/fragment injection in host, non-http(s) schemes, control chars
        assert_eq!(extract_domain("https://public.com@127.0.0.1/v1"), None);
        assert_eq!(extract_domain("https://public.com@evil.com/v1"), None);
        assert_eq!(
            extract_domain("https://evil.com?sz=999"),
            Some("evil.com".to_string())
        );
        assert_eq!(
            extract_domain("https://evil.com#frag"),
            Some("evil.com".to_string())
        );
        assert_eq!(extract_domain("https://evil.com%2Ffoo/v1"), None);
        assert_eq!(extract_domain("https://evil.com\n/v1"), None);
        assert_eq!(extract_domain("javascript://alert(1)"), None);
        assert_eq!(extract_domain("file:///etc/passwd"), None);
        assert_eq!(extract_domain("https://evil.com:notaport/v1"), None);
        assert_eq!(extract_domain(""), None);
    }

    #[test]
    fn is_loopback_or_private_host_blocks_ipv4_compatible_and_reserved_ranges() {
        assert!(is_loopback_or_private_host("::127.0.0.1"));
        assert!(is_loopback_or_private_host("::169.254.169.254"));
        assert!(is_loopback_or_private_host("0.1.2.3"));
        assert!(is_loopback_or_private_host("198.18.0.1"));
        assert!(is_loopback_or_private_host("240.0.0.1"));
        assert!(is_loopback_or_private_host("224.0.0.1"));
        assert!(is_loopback_or_private_host("ff02::1"));
        assert!(!is_loopback_or_private_host("8.8.8.8"));
        assert!(!is_loopback_or_private_host("api.openai.com"));
    }
}
