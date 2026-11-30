//! Builtin proxy source definitions and registry.

use super::models::{
    CLEARPROXY_URL, GEONODE_URL, GITHUB_LISTS_BASE_URL, GPROXYNET_URL, PROXIFLY_URL, PROXMINT_URL,
    PROXYSCRAPE_CDN_URL, PROXYSCRAPE_V4_URL, PROXYSCRAPER_URL, ScrapedProxy, VAKHOV_URL,
    VPSLAB_URL,
};
use super::scrapers::{
    fetch_protocol_proxies, fetch_protocol_proxies_with_client, sync_geonode,
    sync_geonode_with_client, sync_github_lists, sync_github_lists_with_client, sync_gproxynet,
    sync_gproxynet_with_client, sync_proxifly, sync_proxifly_with_client, sync_proxmint,
    sync_proxmint_with_client, sync_public_proxy_text, sync_public_proxy_text_with_client,
    sync_vakhov, sync_vakhov_with_client,
};
use openproxy_adapters::upstream::UpstreamClient;
use std::sync::Arc;

pub type SyncWithClientFn =
    fn(
        Arc<UpstreamClient>,
        &str,
    ) -> futures::future::BoxFuture<'static, crate::error::Result<Vec<ScrapedProxy>>>;

pub struct BuiltinProxySourceDef {
    pub id: &'static str,
    pub name: &'static str,
    pub url: &'static str,
    pub scraped_sources: &'static [&'static str],
    pub sync_fn:
        fn(&str) -> futures::future::BoxFuture<'static, crate::error::Result<Vec<ScrapedProxy>>>,
    pub(crate) sync_with_client: SyncWithClientFn,
}

impl BuiltinProxySourceDef {
    pub fn find_by_id(id: &str) -> Option<&'static BuiltinProxySourceDef> {
        BUILTIN_PROXY_SOURCES.iter().find(|s| s.id == id)
    }
}

pub static BUILTIN_PROXY_SOURCES: &[BuiltinProxySourceDef] = &[
    BuiltinProxySourceDef {
        id: "builtin_proxifly",
        name: "Proxifly (Built-in)",
        url: PROXIFLY_URL,
        scraped_sources: &["proxifly"],
        sync_fn: |url| {
            let u = url.to_string();
            Box::pin(async move { sync_proxifly(&u).await })
        },
        sync_with_client: |client, url| {
            let u = url.to_string();
            Box::pin(async move { sync_proxifly_with_client(&client, &u).await })
        },
    },
    BuiltinProxySourceDef {
        id: "builtin_github",
        name: "GitHub Lists (Built-in)",
        url: GITHUB_LISTS_BASE_URL,
        scraped_sources: &[
            "iplocate",
            "hideip",
            "r00tee",
            "anonymouswork",
            "kael_odin",
            "thespeedx",
            "monosans",
        ],
        sync_fn: |url| {
            let u = url.to_string();
            Box::pin(async move { sync_github_lists(&u).await })
        },
        sync_with_client: |client, url| {
            let u = url.to_string();
            Box::pin(async move { sync_github_lists_with_client(&client, &u).await })
        },
    },
    BuiltinProxySourceDef {
        id: "builtin_proxmint",
        name: "Proxmint (Built-in)",
        url: PROXMINT_URL,
        scraped_sources: &["proxmint"],
        sync_fn: |url| {
            let u = url.to_string();
            Box::pin(async move { sync_proxmint(&u).await })
        },
        sync_with_client: |client, url| {
            let u = url.to_string();
            Box::pin(async move { sync_proxmint_with_client(&client, &u).await })
        },
    },
    BuiltinProxySourceDef {
        id: "builtin_proxyscrape",
        name: "ProxyScrape (Built-in)",
        url: PROXYSCRAPE_CDN_URL,
        scraped_sources: &["proxyscrape_cdn"],
        sync_fn: |url| {
            let u = url.to_string();
            Box::pin(async move {
                fetch_protocol_proxies(&u, "proxyscrape_cdn", "ProxyScrape CDN").await
            })
        },
        sync_with_client: |client, url| {
            let u = url.to_string();
            Box::pin(async move {
                fetch_protocol_proxies_with_client(
                    &client,
                    &u,
                    "proxyscrape_cdn",
                    "ProxyScrape CDN",
                )
                .await
            })
        },
    },
    BuiltinProxySourceDef {
        id: "builtin_proxyscrape_v4",
        name: "ProxyScrape v4 (Built-in)",
        url: PROXYSCRAPE_V4_URL,
        scraped_sources: &["proxyscrape_v4"],
        sync_fn: |url| {
            let u = url.to_string();
            Box::pin(async move { sync_public_proxy_text(&u, "proxyscrape_v4", None).await })
        },
        sync_with_client: |client, url| {
            let u = url.to_string();
            Box::pin(async move {
                sync_public_proxy_text_with_client(&client, &u, "proxyscrape_v4", None).await
            })
        },
    },
    BuiltinProxySourceDef {
        id: "builtin_proxyscraper",
        name: "ProxyScraper SOCKS5 (Built-in)",
        url: PROXYSCRAPER_URL,
        scraped_sources: &["proxyscraper"],
        sync_fn: |url| {
            let u = url.to_string();
            Box::pin(
                async move { sync_public_proxy_text(&u, "proxyscraper", Some("socks5")).await },
            )
        },
        sync_with_client: |client, url| {
            let u = url.to_string();
            Box::pin(async move {
                sync_public_proxy_text_with_client(&client, &u, "proxyscraper", Some("socks5"))
                    .await
            })
        },
    },
    BuiltinProxySourceDef {
        id: "builtin_vpslab",
        name: "VPSLab SOCKS5 (Built-in)",
        url: VPSLAB_URL,
        scraped_sources: &["vpslab"],
        sync_fn: |url| {
            let u = url.to_string();
            Box::pin(async move { sync_public_proxy_text(&u, "vpslab", Some("socks5")).await })
        },
        sync_with_client: |client, url| {
            let u = url.to_string();
            Box::pin(async move {
                sync_public_proxy_text_with_client(&client, &u, "vpslab", Some("socks5")).await
            })
        },
    },
    BuiltinProxySourceDef {
        id: "builtin_geonode",
        name: "Geonode (Built-in)",
        url: GEONODE_URL,
        scraped_sources: &["geonode"],
        sync_fn: |url| {
            let u = url.to_string();
            Box::pin(async move { sync_geonode(&u).await })
        },
        sync_with_client: |client, url| {
            let u = url.to_string();
            Box::pin(async move { sync_geonode_with_client(&client, &u).await })
        },
    },
    BuiltinProxySourceDef {
        id: "builtin_clearproxy",
        name: "ClearProxy (Built-in)",
        url: CLEARPROXY_URL,
        scraped_sources: &["clearproxy"],
        sync_fn: |url| {
            let u = url.to_string();
            Box::pin(async move { fetch_protocol_proxies(&u, "clearproxy", "ClearProxy").await })
        },
        sync_with_client: |client, url| {
            let u = url.to_string();
            Box::pin(async move {
                fetch_protocol_proxies_with_client(&client, &u, "clearproxy", "ClearProxy").await
            })
        },
    },
    BuiltinProxySourceDef {
        id: "builtin_vakhov",
        name: "Vakhov (Built-in)",
        url: VAKHOV_URL,
        scraped_sources: &["vakhov"],
        sync_fn: |url| {
            let u = url.to_string();
            Box::pin(async move { sync_vakhov(&u).await })
        },
        sync_with_client: |client, url| {
            let u = url.to_string();
            Box::pin(async move { sync_vakhov_with_client(&client, &u).await })
        },
    },
    BuiltinProxySourceDef {
        id: "builtin_gproxynet",
        name: "GProxyNet (Built-in)",
        url: GPROXYNET_URL,
        scraped_sources: &["gproxynet"],
        sync_fn: |url| {
            let u = url.to_string();
            Box::pin(async move { sync_gproxynet(&u).await })
        },
        sync_with_client: |client, url| {
            let u = url.to_string();
            Box::pin(async move { sync_gproxynet_with_client(&client, &u).await })
        },
    },
];
