//! Production and test HTTP transports for `UpstreamClient`.

use std::sync::Arc;

use super::client::{format_hyper_error, hyper_source_connector_error, hyper_source_phase};
use super::connector::{
    CALL_ALLOW_LOOPBACK, CALL_PROXY, CALL_TIMEOUTS, PhasedConnector, PhasedTimeouts,
};
use super::error::UpstreamError;
use super::phases::UpstreamPhase;
use super::request_body::RequestBody;
use super::response::TransportBody;
use super::upload::ObservedConnector;
use dashmap::DashMap;
use http::{Request, Uri};
use hyper_util::client::legacy::Client as HyperClient;
use hyper_util::client::legacy::connect::Connection as HyperConnection;

pub(crate) trait UpstreamTransport: Send + Sync + std::fmt::Debug {
    fn send_request(
        &self,
        req: Request<RequestBody>,
        connector_timeouts: PhasedTimeouts,
        proxy_url: Option<String>,
        allow_loopback: bool,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<http::Response<TransportBody>, UpstreamError>>
                + Send
                + '_,
        >,
    >;

    fn phase_hint(&self) -> Option<UpstreamPhase>;

    fn uses_cooperative_connection(
        &self,
        _req: &Request<RequestBody>,
        _proxy: Option<&str>,
    ) -> bool {
        false
    }
}

/// A hyper-based HTTP client with per-phase timeouts and a per-host
/// connection pool.
///
type PhasedHyperClient = HyperClient<ObservedConnector<PhasedConnector>, RequestBody>;

const MAX_PROXY_CLIENTS: usize = 48;
const PROXY_CLIENT_MAX_IDLE_PER_HOST: usize = 4;
const PROXY_CLIENT_IDLE_MS: u64 = 10 * 60 * 1000;
const PROXY_CLIENT_REAPER_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);
const H2_INITIAL_STREAM_WINDOW: u32 = 256 * 1024;
const H2_INITIAL_CONNECTION_WINDOW: u32 = 1024 * 1024;

struct AtomicFlagGuard<'a>(&'a std::sync::atomic::AtomicBool);

impl Drop for AtomicFlagGuard<'_> {
    fn drop(&mut self) {
        self.0.store(false, std::sync::atomic::Ordering::Release);
    }
}

#[derive(Debug)]
pub(crate) struct ProxyClientEntry {
    client: PhasedHyperClient,
    last_used_ms: std::sync::atomic::AtomicU64,
}

fn build_hyper_client(max_idle_per_host: usize) -> PhasedHyperClient {
    let connector = PhasedConnector::with_defaults();
    HyperClient::builder(TaskLocalExecutor)
        .pool_max_idle_per_host(max_idle_per_host)
        .pool_idle_timeout(std::time::Duration::from_secs(20))
        .pool_timer(hyper_util::rt::TokioTimer::new())
        .timer(hyper_util::rt::TokioTimer::new())
        .http2_initial_stream_window_size(H2_INITIAL_STREAM_WINDOW)
        .http2_initial_connection_window_size(H2_INITIAL_CONNECTION_WINDOW)
        .build(ObservedConnector(connector))
}

fn is_connection_close(req: &Request<RequestBody>) -> bool {
    req.headers()
        .get_all(http::header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(','))
        .any(|tok| tok.trim().eq_ignore_ascii_case("close"))
}

#[derive(Debug)]
pub(crate) struct ProductionTransport {
    pub(crate) direct_client: PhasedHyperClient,
    pub(crate) direct_client_loopback: PhasedHyperClient,
    pub(crate) ephemeral_proxy_client: PhasedHyperClient,
    pub(crate) proxy_clients: Arc<DashMap<(String, bool), ProxyClientEntry>>,
    evicting: std::sync::atomic::AtomicBool,
}

impl ProductionTransport {
    pub(crate) fn new() -> Self {
        let proxy_clients: Arc<DashMap<(String, bool), ProxyClientEntry>> =
            Arc::new(DashMap::with_shard_amount(4));
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            let weak = Arc::downgrade(&proxy_clients);
            handle.spawn(async move {
                let mut interval = tokio::time::interval(PROXY_CLIENT_REAPER_INTERVAL);
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                interval.tick().await;
                loop {
                    interval.tick().await;
                    let Some(map) = weak.upgrade() else {
                        break;
                    };
                    let cutoff = openproxy_types::now_ms().saturating_sub(PROXY_CLIENT_IDLE_MS);
                    let before = map.len();
                    map.retain(|_, entry| {
                        entry
                            .last_used_ms
                            .load(std::sync::atomic::Ordering::Relaxed)
                            >= cutoff
                    });
                    if map.len() < before && map.len().saturating_mul(4) < map.capacity() {
                        map.shrink_to_fit();
                    }
                }
            });
        }
        Self {
            direct_client: build_hyper_client(8),
            direct_client_loopback: build_hyper_client(8),
            ephemeral_proxy_client: build_hyper_client(0),
            proxy_clients,
            evicting: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn evict_proxy_clients_if_full(&self, now_ms: u64) {
        if self.proxy_clients.len() < MAX_PROXY_CLIENTS {
            return;
        }
        if self
            .evicting
            .compare_exchange(
                false,
                true,
                std::sync::atomic::Ordering::Acquire,
                std::sync::atomic::Ordering::Relaxed,
            )
            .is_err()
        {
            return;
        }
        let _guard = AtomicFlagGuard(&self.evicting);
        let cutoff = now_ms.saturating_sub(PROXY_CLIENT_IDLE_MS);
        self.proxy_clients.retain(|_, entry| {
            entry
                .last_used_ms
                .load(std::sync::atomic::Ordering::Relaxed)
                >= cutoff
        });
        while self.proxy_clients.len() >= MAX_PROXY_CLIENTS {
            let Some(oldest_key) = self
                .proxy_clients
                .iter()
                .min_by_key(|entry| {
                    entry
                        .value()
                        .last_used_ms
                        .load(std::sync::atomic::Ordering::Relaxed)
                })
                .map(|entry| entry.key().clone())
            else {
                break;
            };
            self.proxy_clients.remove(&oldest_key);
        }
        if self.proxy_clients.len().saturating_mul(4) < self.proxy_clients.capacity() {
            self.proxy_clients.shrink_to_fit();
        }
    }

    pub(crate) fn client_for_proxy(
        &self,
        proxy_url: Option<&str>,
        allow_loopback: bool,
    ) -> HyperClient<ObservedConnector<PhasedConnector>, RequestBody> {
        match proxy_url {
            None => {
                if allow_loopback {
                    self.direct_client_loopback.clone()
                } else {
                    self.direct_client.clone()
                }
            }
            Some(proxy) => {
                let now_ms = openproxy_types::now_ms();
                let key = (proxy.to_string(), allow_loopback);
                if let Some(entry) = self.proxy_clients.get(&key) {
                    entry
                        .last_used_ms
                        .store(now_ms, std::sync::atomic::Ordering::Relaxed);
                    entry.client.clone()
                } else {
                    let client = build_hyper_client(PROXY_CLIENT_MAX_IDLE_PER_HOST);
                    self.evict_proxy_clients_if_full(now_ms);
                    self.proxy_clients.insert(
                        key,
                        ProxyClientEntry {
                            client: client.clone(),
                            last_used_ms: std::sync::atomic::AtomicU64::new(now_ms),
                        },
                    );
                    client
                }
            }
        }
    }
}

impl UpstreamTransport for ProductionTransport {
    fn send_request(
        &self,
        req: Request<RequestBody>,
        connector_timeouts: PhasedTimeouts,
        proxy_url: Option<String>,
        allow_loopback: bool,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<http::Response<TransportBody>, UpstreamError>>
                + Send
                + '_,
        >,
    > {
        // Ephemeral `Connection: close` proxy requests (e.g. proxy-pool probes)
        // share one zero-idle client instead of thrashing `proxy_clients`.
        let client = if proxy_url.is_some() && is_connection_close(&req) {
            self.ephemeral_proxy_client.clone()
        } else {
            self.client_for_proxy(proxy_url.as_deref(), allow_loopback)
        };
        Box::pin(async move {
            let fut = async move {
                client
                    .request(req)
                    .await
                    .map(|r| r.map(TransportBody::Legacy))
                    .map_err(|e| {
                        if let Some(up_err) = hyper_source_connector_error(&e) {
                            return up_err;
                        }
                        let phase = hyper_source_phase(&e);
                        let msg = format_hyper_error(&e);
                        match phase {
                            Some(p) => UpstreamError::Timeout(p),
                            None => UpstreamError::Http(msg),
                        }
                    })
            };
            let fut = CALL_PROXY.scope(proxy_url, fut);
            let fut = CALL_ALLOW_LOOPBACK.scope(allow_loopback, fut);
            let fut = CALL_TIMEOUTS.scope(connector_timeouts, fut);
            fut.await
        })
    }

    fn phase_hint(&self) -> Option<UpstreamPhase> {
        None
    }
}

#[cfg(feature = "upstream-hyper")]
pub(super) struct TestTransport<C> {
    pub(super) hyper: HyperClient<ObservedConnector<C>, RequestBody>,
    pub(super) phase_hint: Option<UpstreamPhase>,
}

impl<C, T> std::fmt::Debug for TestTransport<C>
where
    C: tower_service::Service<
            Uri,
            Response = T,
            Error = Box<dyn std::error::Error + Send + Sync>,
            Future: Send + Unpin + 'static,
        > + Send
        + Sync
        + 'static,
    T: hyper::rt::Read + hyper::rt::Write + HyperConnection + Unpin + Send + 'static,
{
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TestTransport")
            .field("phase_hint", &self.phase_hint)
            .finish_non_exhaustive()
    }
}

impl<C, T> UpstreamTransport for TestTransport<C>
where
    C: tower_service::Service<
            Uri,
            Response = T,
            Error = Box<dyn std::error::Error + Send + Sync>,
            Future: Send + Unpin + 'static,
        > + Send
        + Sync
        + Clone
        + 'static,
    T: hyper::rt::Read + hyper::rt::Write + HyperConnection + Unpin + Send + 'static,
{
    fn send_request(
        &self,
        req: Request<RequestBody>,
        connector_timeouts: PhasedTimeouts,
        proxy_url: Option<String>,
        allow_loopback: bool,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<http::Response<TransportBody>, UpstreamError>>
                + Send
                + '_,
        >,
    > {
        Box::pin(async move {
            let fut = async move {
                self.hyper
                    .request(req)
                    .await
                    .map(|r| r.map(TransportBody::Legacy))
                    .map_err(|e| {
                        if let Some(phase) = hyper_source_phase(&e) {
                            return UpstreamError::Timeout(phase);
                        }
                        if e.is_connect() {
                            UpstreamError::Connection(e.to_string())
                        } else {
                            UpstreamError::Http(format_hyper_error(&e))
                        }
                    })
            };
            let fut = CALL_PROXY.scope(proxy_url, fut);
            let fut = CALL_ALLOW_LOOPBACK.scope(allow_loopback, fut);
            let fut = CALL_TIMEOUTS.scope(connector_timeouts, fut);
            fut.await
        })
    }

    fn phase_hint(&self) -> Option<UpstreamPhase> {
        self.phase_hint
    }
}

#[cfg(feature = "upstream-hyper")]
#[derive(Clone)]
struct TaskLocalExecutor;

#[cfg(feature = "upstream-hyper")]
impl<F> hyper::rt::Executor<F> for TaskLocalExecutor
where
    F: std::future::Future + Send + 'static,
    F::Output: Send + 'static,
{
    fn execute(&self, future: F) {
        let timeouts = CALL_TIMEOUTS.try_with(|t| *t).ok();
        let proxy = CALL_PROXY.try_with(std::clone::Clone::clone).ok().flatten();

        let fut = async move {
            match (timeouts, proxy) {
                (Some(t), Some(p)) => {
                    CALL_TIMEOUTS
                        .scope(t, CALL_PROXY.scope(Some(p), future))
                        .await
                }
                (Some(t), None) => CALL_TIMEOUTS.scope(t, future).await,
                (None, Some(p)) => CALL_PROXY.scope(Some(p), future).await,
                (None, None) => future.await,
            }
        };
        tokio::spawn(fut);
    }
}
