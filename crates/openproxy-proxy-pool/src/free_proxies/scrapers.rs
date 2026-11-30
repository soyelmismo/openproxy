//! Upstream scrapers and parsers for free proxy providers.

use super::models::{SHARED_PROXY_CLIENT, ScrapedProxy};
use openproxy_adapters::upstream::{TimeoutProfile, UpstreamRequest};
use std::sync::Arc;

#[derive(serde::Deserialize)]
struct ProxiflyGeo {
    country: Option<String>,
}

#[derive(serde::Deserialize)]
struct ProxiflyItem {
    ip: String,
    port: u16,
    protocol: String,
    geolocation: Option<ProxiflyGeo>,
}

pub(super) const MAX_FEED_BYTES: usize = 2 * 1024 * 1024;
pub(super) const MAX_PROXIES_PER_SOURCE: usize = 20_000;

pub(super) async fn read_bounded_body(
    mut res: openproxy_adapters::upstream::UpstreamResponse,
    max_bytes: usize,
    label: &str,
) -> crate::error::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    while let Some(chunk) = res
        .body
        .next_chunk()
        .await
        .map_err(|e| crate::error::CoreError::Internal(format!("{label} body error: {e}")))?
    {
        if chunk.len() > max_bytes.saturating_sub(bytes.len()) {
            return Err(crate::error::CoreError::Internal(format!(
                "{label} feed exceeds {max_bytes} bytes"
            )));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

pub(crate) async fn fetch_upstream_json<T: serde::de::DeserializeOwned>(
    url: &str,
    name: &str,
) -> crate::error::Result<T> {
    let client = &*SHARED_PROXY_CLIENT;
    let req = UpstreamRequest::get(url);
    let cancel = openproxy_adapters::upstream::CancellationToken::new();
    let res = client
        .call(req, TimeoutProfile::ModelDiscovery, cancel)
        .await
        .map_err(|e| crate::error::CoreError::Internal(format!("{name} HTTP error: {e:?}")))?;

    if res.status != 200 {
        return Err(crate::error::CoreError::Internal(format!(
            "{name} HTTP status: {}",
            res.status
        )));
    }

    let body_bytes = read_bounded_body(res, MAX_FEED_BYTES, name).await?;
    serde_json::from_slice(&body_bytes)
        .map_err(|e| crate::error::CoreError::Internal(format!("{name} JSON error: {e}")))
}

pub async fn sync_proxifly(url: &str) -> crate::error::Result<Vec<ScrapedProxy>> {
    let items: Vec<ProxiflyItem> = fetch_upstream_json(url, "Proxifly").await?;

    let list = items
        .into_iter()
        .take(MAX_PROXIES_PER_SOURCE)
        .map(|item| {
            let country_code = item
                .geolocation
                .and_then(|g| g.country)
                .filter(|c| !c.is_empty());
            ScrapedProxy {
                source: "proxifly".to_string(),
                host: item.ip,
                port: item.port,
                r#type: item.protocol.to_lowercase(),
                country_code,
                username: None,
                password: None,
                priority: 0,
            }
        })
        .collect();
    Ok(list)
}

pub fn parse_proxy_host_port(proxy: &str) -> Option<(String, u16)> {
    let (host, port, tail) = split_host_port(proxy)?;
    tail.is_none().then_some((host, port))
}

pub fn parse_plain_proxy_lines(text: &str, src_name: &str, proto: &str) -> Vec<ScrapedProxy> {
    text.lines()
        .filter_map(|line| parse_proxy_line(line, src_name, 0, proto))
        .collect()
}

async fn fetch_github_proxy_file(
    client: &Arc<openproxy_adapters::upstream::UpstreamClient>,
    src_name: &str,
    proto: &str,
    url: &str,
) -> Vec<ScrapedProxy> {
    let req = openproxy_adapters::upstream::UpstreamRequest::get(url);
    let cancel = openproxy_adapters::upstream::CancellationToken::new();
    let Ok(res) = client
        .call(
            req,
            openproxy_adapters::upstream::TimeoutProfile::ModelDiscovery,
            cancel,
        )
        .await
    else {
        return Vec::new();
    };
    if res.status != 200 {
        return Vec::new();
    }
    let Ok(body_bytes) = read_bounded_body(res, MAX_FEED_BYTES, src_name).await else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&body_bytes);
    let mut parsed = parse_plain_proxy_lines(&text, src_name, proto);
    parsed.truncate(MAX_PROXIES_PER_SOURCE);
    parsed
}

pub async fn sync_github_lists(base_url: &str) -> crate::error::Result<Vec<ScrapedProxy>> {
    let client = &*SHARED_PROXY_CLIENT;
    let mut list = Vec::new();
    let sources: &[(&str, &str, &[&str])] = &[
        (
            "iplocate",
            "{base}/iplocate/free-proxy-list/main/protocols/{}.txt",
            &["http", "https", "socks4", "socks5"],
        ),
        (
            "hideip",
            "{base}/zloi-user/hideip.me/main/{}.txt",
            &["http", "socks4", "socks5"],
        ),
        (
            "r00tee",
            "{base}/r00tee/Proxy-List/main/Socks5.txt",
            &["socks5"],
        ),
        (
            "anonymouswork",
            "{base}/Anonym0usWork1221/Free-Proxies/main/proxy_files/https_proxies.txt",
            &["https"],
        ),
        (
            "kael_odin",
            "{base}/kael-odin/awesome-free-proxy-list/main/proxies/{}.txt",
            &["http", "https", "socks4", "socks5"],
        ),
        (
            "thespeedx",
            "{base}/TheSpeedX/PROXY-List/master/{}.txt",
            &["http", "socks4", "socks5"],
        ),
        (
            "monosans",
            "{base}/monosans/proxy-list/main/proxies/{}.txt",
            &["socks5"],
        ),
    ];

    for &(src_name, url_template, protocols) in sources {
        for &proto in protocols {
            let url = url_template
                .replace("{base}", base_url)
                .replace("{}", proto);
            let remaining = MAX_PROXIES_PER_SOURCE.saturating_sub(list.len());
            if remaining == 0 {
                break;
            }
            let mut proxies = fetch_github_proxy_file(client, src_name, proto, &url).await;
            proxies.truncate(remaining);
            list.append(&mut proxies);
        }
    }
    Ok(list)
}

#[derive(serde::Deserialize)]
struct ProxmintItem {
    ip: String,
    port: u16,
    protocol: String,
    country: Option<String>,
}

#[derive(serde::Deserialize)]
struct ProxmintResponse {
    proxies: Vec<ProxmintItem>,
}

pub async fn sync_proxmint(url: &str) -> crate::error::Result<Vec<ScrapedProxy>> {
    let body: ProxmintResponse = fetch_upstream_json(url, "Proxmint").await?;

    let list = body
        .proxies
        .into_iter()
        .take(MAX_PROXIES_PER_SOURCE)
        .map(|p| ScrapedProxy {
            source: "proxmint".to_string(),
            host: p.ip,
            port: p.port,
            r#type: p.protocol.to_lowercase(),
            country_code: p.country.filter(|c| !c.is_empty()),
            username: None,
            password: None,
            priority: 10,
        })
        .collect();
    Ok(list)
}

#[derive(serde::Deserialize)]
struct ProtocolProxyItem {
    ip: String,
    port: u16,
    protocol: String,
    country_code: Option<String>,
}

async fn fetch_protocol_proxies(
    url: &str,
    source: &str,
    label: &str,
) -> crate::error::Result<Vec<ScrapedProxy>> {
    let items: Vec<ProtocolProxyItem> = fetch_upstream_json(url, label).await?;

    let list = items
        .into_iter()
        .take(MAX_PROXIES_PER_SOURCE)
        .map(|item| ScrapedProxy {
            source: source.to_string(),
            host: item.ip,
            port: item.port,
            r#type: item.protocol.to_lowercase(),
            country_code: item.country_code.filter(|c| !c.is_empty()),
            username: None,
            password: None,
            priority: 0,
        })
        .collect();
    Ok(list)
}

pub async fn sync_proxyscrape_cdn(url: &str) -> crate::error::Result<Vec<ScrapedProxy>> {
    fetch_protocol_proxies(url, "proxyscrape_cdn", "ProxyScrape CDN").await
}

pub(super) async fn sync_public_proxy_text(
    url: &str,
    source: &str,
    default_protocol: Option<&str>,
) -> crate::error::Result<Vec<ScrapedProxy>> {
    use crate::error::CoreError;
    use openproxy_adapters::upstream::is_private_or_reserved;
    use openproxy_types::proxy_endpoint::canonical_scheme;
    use std::net::IpAddr;

    let res = SHARED_PROXY_CLIENT
        .call(
            UpstreamRequest::get(url),
            TimeoutProfile::ModelDiscovery,
            openproxy_adapters::upstream::CancellationToken::new(),
        )
        .await
        .map_err(|e| CoreError::Internal(format!("{source} HTTP error: {e}")))?;
    if res.status != 200 {
        return Err(CoreError::Internal(format!(
            "{source} HTTP status: {}",
            res.status
        )));
    }
    let bytes = read_bounded_body(res, MAX_FEED_BYTES, source).await?;
    let text = std::str::from_utf8(&bytes)
        .map_err(|e| CoreError::Internal(format!("{source} UTF-8 error: {e}")))?;
    let proxies: Vec<_> = text
        .trim_start_matches('\u{feff}')
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let (scheme, endpoint) = match line.split_once("://") {
                Some(pair) => pair,
                None => (default_protocol?, line),
            };
            let proto = canonical_scheme(scheme)?;
            if default_protocol.is_some_and(|expected| expected != proto) {
                return None;
            }
            let (host, port) = parse_proxy_host_port(endpoint)?;
            let ip = host.parse::<IpAddr>().ok()?.to_canonical();
            if is_private_or_reserved(&ip) || ip.is_multicast() {
                return None;
            }
            Some(ScrapedProxy {
                source: source.to_string(),
                host: ip.to_string(),
                port,
                r#type: proto.to_string(),
                country_code: None,
                username: None,
                password: None,
                priority: 0,
            })
        })
        .take(MAX_PROXIES_PER_SOURCE)
        .collect();
    if proxies.is_empty() {
        return Err(CoreError::Internal(format!(
            "{source} feed has no valid public endpoints"
        )));
    }
    Ok(proxies)
}

#[derive(serde::Deserialize)]
struct GeonodeItem {
    ip: String,
    port: String,
    protocols: Vec<String>,
    country: Option<String>,
}

#[derive(serde::Deserialize)]
struct GeonodeResponse {
    data: Vec<GeonodeItem>,
}

pub async fn sync_geonode(url: &str) -> crate::error::Result<Vec<ScrapedProxy>> {
    let client = &*SHARED_PROXY_CLIENT;
    let mut req = UpstreamRequest::get(url);
    req.headers.insert(
        http::header::ACCEPT,
        http::HeaderValue::from_static("application/json"),
    );
    req.headers.insert(
        http::header::USER_AGENT,
        http::HeaderValue::from_static("Mozilla/5.0 (X11; Linux x86_64)"),
    );
    let cancel = openproxy_adapters::upstream::CancellationToken::new();
    let res = client
        .call(req, TimeoutProfile::ModelDiscovery, cancel)
        .await
        .map_err(|e| crate::error::CoreError::Internal(format!("Geonode HTTP error: {e:?}")))?;

    if res.status != 200 {
        return Err(crate::error::CoreError::Internal(format!(
            "Geonode HTTP status: {}",
            res.status
        )));
    }

    let body_bytes = read_bounded_body(res, MAX_FEED_BYTES, "Geonode").await?;
    let body: GeonodeResponse = serde_json::from_slice(&body_bytes)
        .map_err(|e| crate::error::CoreError::Internal(format!("Geonode JSON error: {e}")))?;

    let list = body
        .data
        .into_iter()
        .filter_map(|item| {
            let port = item.port.parse::<u16>().ok()?;
            let proto = item
                .protocols
                .into_iter()
                .next()
                .unwrap_or_else(|| "http".to_string());
            Some(ScrapedProxy {
                source: "geonode".to_string(),
                host: item.ip,
                port,
                r#type: proto.to_lowercase(),
                country_code: item.country.filter(|c| !c.is_empty()),
                username: None,
                password: None,
                priority: 0,
            })
        })
        .take(MAX_PROXIES_PER_SOURCE)
        .collect();
    Ok(list)
}

pub async fn sync_clearproxy(url: &str) -> crate::error::Result<Vec<ScrapedProxy>> {
    fetch_protocol_proxies(url, "clearproxy", "ClearProxy").await
}

#[derive(serde::Deserialize)]
struct VakhovItem {
    ip: String,
    port: serde_json::Value,
    country_code: Option<String>,
}

pub fn parse_vakhov_port(port: &serde_json::Value) -> Option<u16> {
    let port = match port {
        serde_json::Value::Number(n) => u16::try_from(n.as_u64()?).ok(),
        serde_json::Value::String(s) => s.parse::<u16>().ok(),
        _ => None,
    }?;
    (port != 0).then_some(port)
}

pub async fn sync_vakhov(url: &str) -> crate::error::Result<Vec<ScrapedProxy>> {
    let items: Vec<VakhovItem> = fetch_upstream_json(url, "Vakhov").await?;

    let list = items
        .into_iter()
        .filter_map(|item| {
            let port = parse_vakhov_port(&item.port)?;
            Some(ScrapedProxy {
                source: "vakhov".to_string(),
                host: item.ip,
                port,
                r#type: "http".to_string(),
                country_code: item.country_code.filter(|c| !c.is_empty()),
                username: None,
                password: None,
                priority: 0,
            })
        })
        .take(MAX_PROXIES_PER_SOURCE)
        .collect();
    Ok(list)
}

#[derive(serde::Deserialize)]
struct GProxyNetItem {
    proxy: String,
    protocol: Option<String>,
    country: Option<String>,
}

pub async fn sync_gproxynet(url: &str) -> crate::error::Result<Vec<ScrapedProxy>> {
    let items: Vec<GProxyNetItem> = fetch_upstream_json(url, "GProxyNet").await?;

    let list = items
        .into_iter()
        .filter_map(|item| {
            let (host, port) = parse_proxy_host_port(&item.proxy)?;
            let proto = item.protocol.unwrap_or_else(|| "http".to_string());
            Some(ScrapedProxy {
                source: "gproxynet".to_string(),
                host,
                port,
                r#type: proto.to_lowercase(),
                country_code: item.country.filter(|c| !c.is_empty()),
                username: None,
                password: None,
                priority: 0,
            })
        })
        .take(MAX_PROXIES_PER_SOURCE)
        .collect();
    Ok(list)
}

pub fn parse_custom_proxy_auth(auth_part: Option<&str>) -> (Option<String>, Option<String>) {
    match auth_part {
        Some(auth) => match auth.split_once(':') {
            Some((u, p)) => (Some(u.trim().to_string()), Some(p.trim().to_string())),
            None => (Some(auth.trim().to_string()), None),
        },
        None => (None, None),
    }
}

pub fn parse_custom_proxy_line(
    line: &str,
    source_name: &str,
    priority: i32,
) -> Option<ScrapedProxy> {
    parse_proxy_line(line, source_name, priority, "http")
}

fn split_host_port(value: &str) -> Option<(String, u16, Option<&str>)> {
    use openproxy_types::proxy_endpoint::canonical_host;
    let value = value.trim();
    let (host, rest) = if value.starts_with('[') {
        let close = value.find(']')?;
        (
            &value[..=close],
            value[close + 1..].trim_start().strip_prefix(':')?,
        )
    } else {
        value.split_once(':')?
    };
    let (port, tail) = rest
        .split_once(':')
        .map_or((rest, None), |(p, a)| (p, Some(a)));
    let port = port.trim().parse::<u16>().ok().filter(|p| *p != 0)?;
    Some((canonical_host(host)?, port, tail))
}

fn parse_proxy_line(
    line: &str,
    source_name: &str,
    priority: i32,
    default: &str,
) -> Option<ScrapedProxy> {
    use openproxy_types::proxy_endpoint::{canonical_scheme, decode_userinfo, valid_auth};
    let line = line.trim_start_matches('\u{feff}').trim();
    let (scheme, address) = line.split_once("://").unwrap_or((default, line));
    let proto = canonical_scheme(scheme)?;
    let (host, port, username, password) = if let Some((userinfo, endpoint)) =
        address.split_once('@')
        && let Some((host, port)) = parse_proxy_host_port(endpoint)
    {
        let (user, pass) = userinfo
            .split_once(':')
            .map_or((userinfo, None), |(u, p)| (u, Some(p)));
        (
            host,
            port,
            Some(decode_userinfo(user)?),
            match pass {
                Some(p) => Some(decode_userinfo(p)?),
                None => None,
            },
        )
    } else {
        let (host, port, tail) = split_host_port(address)?;
        let (user, pass) = parse_custom_proxy_auth(tail);
        (host, port, user, pass)
    };
    if !valid_auth(proto, username.as_deref(), password.as_deref()) {
        return None;
    }
    Some(ScrapedProxy {
        source: source_name.to_string(),
        host,
        port,
        r#type: proto.to_string(),
        country_code: None,
        username,
        password,
        priority,
    })
}
