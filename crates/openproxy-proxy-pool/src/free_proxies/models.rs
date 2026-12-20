//! Domain models and URL constants for free proxies and sources.

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct FreeProxy {
    pub id: String,
    pub source: String,
    pub host: String,
    pub port: u16,
    pub r#type: String,
    pub country_code: Option<String>,
    pub status: String,
    pub latency_ms: Option<i64>,
    pub last_validated: Option<String>,
    pub username: Option<String>,
    /// Never expose proxy passwords in serialized API responses.
    #[serde(skip_serializing)]
    pub password: Option<String>,
    pub priority: i32,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone)]
pub struct ScrapedProxy {
    pub source: String,
    pub host: String,
    pub port: u16,
    pub r#type: String,
    pub country_code: Option<String>,
    pub username: Option<String>,
    pub password: Option<String>,
    pub priority: i32,
}

impl ScrapedProxy {
    pub fn public(
        source: impl Into<String>,
        host: impl Into<String>,
        port: u16,
        r#type: impl Into<String>,
        country_code: Option<String>,
        priority: i32,
    ) -> Self {
        Self {
            source: source.into(),
            host: host.into(),
            port,
            r#type: r#type.into(),
            country_code: country_code.filter(|c| !c.is_empty()),
            username: None,
            password: None,
            priority,
        }
    }
}

pub const PROXIFLY_URL: &str =
    "https://cdn.jsdelivr.net/gh/proxifly/free-proxy-list@main/proxies/protocols";
pub const PROXMINT_URL: &str =
    "https://raw.githubusercontent.com/proxmint/free-proxy-list/main/proxies/all.json";
pub const PROXYSCRAPE_CDN_URL: &str =
    "https://cdn.jsdelivr.net/gh/proxyscrape/free-proxy-list@main/proxies/all/data.json";
pub const PROXYSCRAPE_V4_URL: &str = "https://api.proxyscrape.com/v4/free-proxy-list/get?request=get_proxies&proxy_format=protocolipport&format=text&limit=15000";
pub const VPSLAB_URL: &str =
    "https://raw.githubusercontent.com/VPSLabCloud/VPSLab-Free-Proxy-List/main/socks5_all.txt";
pub const GEONODE_URL: &str =
    "https://proxylist.geonode.com/api/proxy-list?limit=500&sort_by=lastChecked&sort_type=desc";
pub const CLEARPROXY_URL: &str =
    "https://raw.githubusercontent.com/ClearProxy/checked-proxy-list/main/{}/json/all.json";
pub const VAKHOV_URL: &str = "https://vakhov.github.io/fresh-proxy-list/proxylist.json";
pub const GPROXYNET_URL: &str =
    "https://raw.githubusercontent.com/gproxynet/free-proxy-list/main/proxies.json";
pub const GITHUB_LISTS_BASE_URL: &str = "https://raw.githubusercontent.com";

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ProxySource {
    pub id: String,
    pub name: String,
    pub url: String,
    pub priority: i32,
    pub active: bool,
    pub is_builtin: bool,
    pub default_protocol: Option<String>,
    pub proxies_total: i64,
    pub proxies_alive: i64,
    pub proxies_dead: i64,
    pub proxies_unknown: i64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CreateProxySourceInput {
    pub name: String,
    pub url: String,
    pub priority: Option<i32>,
    pub active: Option<bool>,
    pub default_protocol: Option<String>,
}

/// Tri-state JSON patch field distinguishing an omitted key (`Missing`),
/// an explicit `null` (`Clear`), and an explicit value (`Set(T)`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum PatchField<T> {
    #[default]
    Missing,
    Clear,
    Set(T),
}

impl<T> PatchField<T> {
    #[must_use]
    pub const fn is_missing(&self) -> bool {
        matches!(self, Self::Missing)
    }
}

impl<'de, T: serde::Deserialize<'de>> serde::Deserialize<'de> for PatchField<T> {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        match Option::<T>::deserialize(deserializer)? {
            Some(v) => Ok(Self::Set(v)),
            None => Ok(Self::Clear),
        }
    }
}

impl<T: serde::Serialize> serde::Serialize for PatchField<T> {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self {
            Self::Missing | Self::Clear => serializer.serialize_none(),
            Self::Set(v) => v.serialize(serializer),
        }
    }
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct UpdateProxySourceInput {
    pub name: Option<String>,
    pub url: Option<String>,
    pub priority: Option<i32>,
    pub active: Option<bool>,
    #[serde(default, skip_serializing_if = "PatchField::is_missing")]
    pub default_protocol: PatchField<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SyncSummary {
    pub fetched: usize,
    pub added: usize,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ProxySummary {
    pub total: usize,
    pub alive: usize,
    pub dead: usize,
    pub unknown: usize,
    pub avg_latency_ms: Option<u32>,
    pub sources: Vec<String>,
    pub protocols: Vec<String>,
}
