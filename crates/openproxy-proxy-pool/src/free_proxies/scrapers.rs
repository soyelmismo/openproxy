//! Upstream scrapers and parsers for free proxy providers.

use std::sync::Arc;

use super::models::ScrapedProxy;
use openproxy_adapters::upstream::{TimeoutProfile, UpstreamClient, UpstreamRequest};
use std::borrow::Cow;
use std::marker::PhantomData;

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

/// Deserializes at most `MAX_PROXIES_PER_SOURCE` items from a JSON array and
/// skips any remaining items via `serde::de::IgnoredAny` without allocating.
struct BoundedVec<T>(Vec<T>);

impl<'de, T: serde::Deserialize<'de>> serde::Deserialize<'de> for BoundedVec<T> {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct BoundedSeqVisitor<T>(PhantomData<T>);

        impl<'de, T: serde::Deserialize<'de>> serde::de::Visitor<'de> for BoundedSeqVisitor<T> {
            type Value = Vec<T>;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a JSON array")
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: serde::de::SeqAccess<'de>,
            {
                let cap = seq.size_hint().unwrap_or(0).min(MAX_PROXIES_PER_SOURCE);
                let mut items = Vec::with_capacity(cap);
                while items.len() < MAX_PROXIES_PER_SOURCE {
                    match seq.next_element::<T>()? {
                        Some(item) => items.push(item),
                        None => return Ok(items),
                    }
                }
                while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
                Ok(items)
            }
        }

        deserializer
            .deserialize_seq(BoundedSeqVisitor(PhantomData))
            .map(Self)
    }
}

pub(super) fn bytes_to_cow_str(bytes: &[u8]) -> Cow<'_, str> {
    match std::str::from_utf8(bytes) {
        Ok(s) => Cow::Borrowed(s),
        Err(_) => String::from_utf8_lossy(bytes),
    }
}

async fn read_bounded_body(
    mut res: openproxy_adapters::upstream::UpstreamResponse,
    max_bytes: usize,
    label: &str,
) -> crate::error::Result<Vec<u8>> {
    const DEFAULT_INITIAL_CAP: usize = 16 * 1024;
    let initial_cap = res
        .headers
        .get(http::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<usize>().ok())
        .map_or(DEFAULT_INITIAL_CAP, |n| n.min(max_bytes))
        .min(max_bytes);
    let mut bytes = Vec::with_capacity(initial_cap);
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

pub(super) async fn fetch_bounded_bytes(
    client: &Arc<UpstreamClient>,
    url: &str,
    label: &str,
    extra_headers: &[(http::header::HeaderName, http::HeaderValue)],
) -> crate::error::Result<Vec<u8>> {
    let mut req = UpstreamRequest::get(url);
    for (name, value) in extra_headers {
        req.headers.insert(name.clone(), value.clone());
    }
    let res = client
        .call(
            req,
            TimeoutProfile::ModelDiscovery,
            openproxy_adapters::upstream::CancellationToken::new(),
        )
        .await
        .map_err(|e| crate::error::CoreError::Internal(format!("{label} HTTP error: {e}")))?;

    if res.status != 200 {
        return Err(crate::error::CoreError::Internal(format!(
            "{label} HTTP status: {}",
            res.status
        )));
    }

    read_bounded_body(res, MAX_FEED_BYTES, label).await
}

async fn fetch_upstream_json<T: serde::de::DeserializeOwned>(
    client: &Arc<UpstreamClient>,
    url: &str,
    name: &str,
) -> crate::error::Result<T> {
    let body_bytes = fetch_bounded_bytes(client, url, name, &[]).await?;
    serde_json::from_slice(&body_bytes)
        .map_err(|e| crate::error::CoreError::Internal(format!("{name} JSON error: {e}")))
}

pub(super) async fn sync_proxifly_with_client(
    client: &Arc<UpstreamClient>,
    url: &str,
) -> crate::error::Result<Vec<ScrapedProxy>> {
    let BoundedVec(items): BoundedVec<ProxiflyItem> =
        fetch_upstream_json(client, url, "Proxifly").await?;

    let list = items
        .into_iter()
        .map(|item| {
            ScrapedProxy::public(
                "proxifly",
                item.ip,
                item.port,
                item.protocol.to_lowercase(),
                item.geolocation.and_then(|g| g.country),
                0,
            )
        })
        .collect();
    Ok(list)
}

pub async fn sync_proxifly(url: &str) -> crate::error::Result<Vec<ScrapedProxy>> {
    let client = UpstreamClient::new();
    sync_proxifly_with_client(&client, url).await
}

pub fn parse_proxy_host_port(proxy: &str) -> Option<(String, u16)> {
    let (host, port, tail) = split_host_port(proxy)?;
    tail.is_none().then_some((host, port))
}

pub fn parse_plain_proxy_lines_with_limit(
    text: &str,
    src_name: &str,
    proto: &str,
    limit: usize,
) -> Vec<ScrapedProxy> {
    text.lines()
        .filter_map(|line| parse_proxy_line(line, src_name, 0, proto))
        .take(limit)
        .collect()
}

pub fn parse_plain_proxy_lines(text: &str, src_name: &str, proto: &str) -> Vec<ScrapedProxy> {
    parse_plain_proxy_lines_with_limit(text, src_name, proto, MAX_PROXIES_PER_SOURCE)
}

async fn fetch_github_proxy_file(
    client: &Arc<UpstreamClient>,
    src_name: &str,
    proto: &str,
    url: &str,
    limit: usize,
) -> Vec<ScrapedProxy> {
    let Ok(body_bytes) = fetch_bounded_bytes(client, url, src_name, &[]).await else {
        return Vec::new();
    };
    let text = bytes_to_cow_str(&body_bytes);
    parse_plain_proxy_lines_with_limit(&text, src_name, proto, limit)
}

pub(super) async fn sync_github_lists_with_client(
    client: &Arc<UpstreamClient>,
    base_url: &str,
) -> crate::error::Result<Vec<ScrapedProxy>> {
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

    'outer: for &(src_name, url_template, protocols) in sources {
        for &proto in protocols {
            let remaining = MAX_PROXIES_PER_SOURCE.saturating_sub(list.len());
            if remaining == 0 {
                break 'outer;
            }
            let url = url_template
                .replace("{base}", base_url)
                .replace("{}", proto);
            let mut proxies =
                fetch_github_proxy_file(client, src_name, proto, &url, remaining).await;
            list.append(&mut proxies);
        }
    }
    Ok(list)
}

pub async fn sync_github_lists(base_url: &str) -> crate::error::Result<Vec<ScrapedProxy>> {
    let client = UpstreamClient::new();
    sync_github_lists_with_client(&client, base_url).await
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
    proxies: BoundedVec<ProxmintItem>,
}

pub(super) async fn sync_proxmint_with_client(
    client: &Arc<UpstreamClient>,
    url: &str,
) -> crate::error::Result<Vec<ScrapedProxy>> {
    let body: ProxmintResponse = fetch_upstream_json(client, url, "Proxmint").await?;

    let list = body
        .proxies
        .0
        .into_iter()
        .map(|p| {
            ScrapedProxy::public(
                "proxmint",
                p.ip,
                p.port,
                p.protocol.to_lowercase(),
                p.country,
                10,
            )
        })
        .collect();
    Ok(list)
}

pub async fn sync_proxmint(url: &str) -> crate::error::Result<Vec<ScrapedProxy>> {
    let client = UpstreamClient::new();
    sync_proxmint_with_client(&client, url).await
}

#[derive(serde::Deserialize)]
struct ProtocolProxyItem {
    ip: String,
    port: u16,
    protocol: String,
    country_code: Option<String>,
}

pub(super) async fn fetch_protocol_proxies_with_client(
    client: &Arc<UpstreamClient>,
    url: &str,
    source: &str,
    label: &str,
) -> crate::error::Result<Vec<ScrapedProxy>> {
    let BoundedVec(items): BoundedVec<ProtocolProxyItem> =
        fetch_upstream_json(client, url, label).await?;

    let list = items
        .into_iter()
        .map(|item| {
            ScrapedProxy::public(
                source,
                item.ip,
                item.port,
                item.protocol.to_lowercase(),
                item.country_code,
                0,
            )
        })
        .collect();
    Ok(list)
}

pub async fn fetch_protocol_proxies(
    url: &str,
    source: &str,
    label: &str,
) -> crate::error::Result<Vec<ScrapedProxy>> {
    let client = UpstreamClient::new();
    fetch_protocol_proxies_with_client(&client, url, source, label).await
}

pub(super) async fn sync_public_proxy_text_with_client(
    client: &Arc<UpstreamClient>,
    url: &str,
    source: &str,
    default_protocol: Option<&str>,
) -> crate::error::Result<Vec<ScrapedProxy>> {
    use crate::error::CoreError;
    use openproxy_adapters::upstream::is_private_or_reserved;
    use openproxy_types::proxy_endpoint::canonical_scheme;
    use std::net::IpAddr;

    let bytes = fetch_bounded_bytes(client, url, source, &[]).await?;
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
            Some(ScrapedProxy::public(
                source,
                ip.to_string(),
                port,
                proto,
                None,
                0,
            ))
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

pub(super) async fn sync_public_proxy_text(
    url: &str,
    source: &str,
    default_protocol: Option<&str>,
) -> crate::error::Result<Vec<ScrapedProxy>> {
    let client = UpstreamClient::new();
    sync_public_proxy_text_with_client(&client, url, source, default_protocol).await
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
    data: BoundedVec<GeonodeItem>,
}

pub(super) async fn sync_geonode_with_client(
    client: &Arc<UpstreamClient>,
    url: &str,
) -> crate::error::Result<Vec<ScrapedProxy>> {
    let headers = [
        (
            http::header::ACCEPT,
            http::HeaderValue::from_static("application/json"),
        ),
        (
            http::header::USER_AGENT,
            http::HeaderValue::from_static("Mozilla/5.0 (X11; Linux x86_64)"),
        ),
    ];
    let body_bytes = fetch_bounded_bytes(client, url, "Geonode", &headers).await?;
    let body: GeonodeResponse = serde_json::from_slice(&body_bytes)
        .map_err(|e| crate::error::CoreError::Internal(format!("Geonode JSON error: {e}")))?;

    let list = body
        .data
        .0
        .into_iter()
        .filter_map(|item| {
            let port = item.port.parse::<u16>().ok()?;
            let proto = item
                .protocols
                .into_iter()
                .next()
                .unwrap_or_else(|| "http".to_string());
            Some(ScrapedProxy::public(
                "geonode",
                item.ip,
                port,
                proto.to_lowercase(),
                item.country,
                0,
            ))
        })
        .collect();
    Ok(list)
}

pub async fn sync_geonode(url: &str) -> crate::error::Result<Vec<ScrapedProxy>> {
    let client = UpstreamClient::new();
    sync_geonode_with_client(&client, url).await
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum VakhovPort {
    Num(u64),
    Str(String),
    Other(serde::de::IgnoredAny),
}

impl VakhovPort {
    fn parse(&self) -> Option<u16> {
        let port = match self {
            Self::Num(n) => u16::try_from(*n).ok(),
            Self::Str(s) => s.parse::<u16>().ok(),
            Self::Other(_) => None,
        }?;
        (port != 0).then_some(port)
    }
}

#[derive(serde::Deserialize)]
struct VakhovItem {
    ip: String,
    port: VakhovPort,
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

pub(super) async fn sync_vakhov_with_client(
    client: &Arc<UpstreamClient>,
    url: &str,
) -> crate::error::Result<Vec<ScrapedProxy>> {
    let BoundedVec(items): BoundedVec<VakhovItem> =
        fetch_upstream_json(client, url, "Vakhov").await?;

    let list = items
        .into_iter()
        .filter_map(|item| {
            let port = item.port.parse()?;
            Some(ScrapedProxy::public(
                "vakhov",
                item.ip,
                port,
                "http",
                item.country_code,
                0,
            ))
        })
        .collect();
    Ok(list)
}

pub async fn sync_vakhov(url: &str) -> crate::error::Result<Vec<ScrapedProxy>> {
    let client = UpstreamClient::new();
    sync_vakhov_with_client(&client, url).await
}

#[derive(serde::Deserialize)]
struct GProxyNetItem {
    proxy: String,
    protocol: Option<String>,
    country: Option<String>,
}

pub(super) async fn sync_gproxynet_with_client(
    client: &Arc<UpstreamClient>,
    url: &str,
) -> crate::error::Result<Vec<ScrapedProxy>> {
    let BoundedVec(items): BoundedVec<GProxyNetItem> =
        fetch_upstream_json(client, url, "GProxyNet").await?;

    let list = items
        .into_iter()
        .filter_map(|item| {
            let (host, port) = parse_proxy_host_port(&item.proxy)?;
            let proto = item.protocol.unwrap_or_else(|| "http".to_string());
            Some(ScrapedProxy::public(
                "gproxynet",
                host,
                port,
                proto.to_lowercase(),
                item.country,
                0,
            ))
        })
        .collect();
    Ok(list)
}

pub async fn sync_gproxynet(url: &str) -> crate::error::Result<Vec<ScrapedProxy>> {
    let client = UpstreamClient::new();
    sync_gproxynet_with_client(&client, url).await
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
