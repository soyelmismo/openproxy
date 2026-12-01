//! `openproxy` — headless LLM proxy binary.
//!
//! Endpoints (per spec §2):
//! - `POST /v1/chat/completions`
//! - `GET  /v1/models`
//! - `GET  /v1/health`
//! - `*    /admin/*`  (CRUD for providers, accounts, combos, models, usage)
//!
//! Startup sequence:

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]
//! 0. Install a process-wide rustls crypto provider (mandatory since
//!    rustls 0.23 — without this, the first TLS handshake to an
//!    upstream HTTPS endpoint panics with `Could not automatically
//!    determine the process-level CryptoProvider`).
//! 1. Load config from `OPENPROXY_CONFIG` (defaults to `./config.toml`).
//! 2. Init `tracing`.
//! 3. Build the shared [`AppState`] (DB pool, master key, adapters, HTTP client).
//! 4. Build the axum router.
//! 5. Bind the configured TCP listener and serve until shutdown.

use openproxy_core::AppConfig;
use std::env;

/// Hard cap on concurrently-accepted TCP connections.
///
/// Security (OP-13): without a cap, an unauthenticated client can open an
/// unbounded number of sockets (each pinning a tokio task + buffers).
const MAX_CONNECTIONS: usize = 16_384;

fn configured_max_connections() -> usize {
    env::var("OPENPROXY_MAX_CONNECTIONS")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(MAX_CONNECTIONS)
}

/// Max time to receive the request head (request line + headers) before the
/// connection is dropped.
///
/// Security (OP-13): without this deadline a slowloris — sockets that drip
/// header bytes — are never closed by hyper's defaults.
const HTTP1_HEADER_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

// mimalloc as the global allocator. glibc malloc retains freed arenas
// aggressively, which inflates idle RSS for long-running services that
// go through bursts of allocation (startup migrations, models.dev sync,
// discovery refresh, large request bodies). mimalloc returns memory to
// the OS more eagerly and typically cuts idle RSS 20-40% on Rust
// services like this one. This must be declared at crate scope so it
// lives for the entire program duration.
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn configure_allocator() {
    unsafe {
        // mimalloc v3 `mi_option_t` indices (verified against libmimalloc-sys 0.1.49):
        // Disallow arena allocation so freed OS pages return immediately via MADV_DONTNEED.
        libmimalloc_sys::mi_option_set(26 /* mi_option_disallow_arena_alloc */, 1);
        // Decommit on purge instead of reset.
        libmimalloc_sys::mi_option_set(5 /* mi_option_purge_decommits */, 1);
        // Disable eager commit for arenas.
        libmimalloc_sys::mi_option_set(4 /* mi_option_arena_eager_commit */, 0);
        // Immediate purge (0 ms delay) so freed OS segments return promptly.
        libmimalloc_sys::mi_option_set(15 /* mi_option_purge_delay */, 0);
        // Reduce initial arena reservation to 16 MiB (in KiB) as fallback.
        libmimalloc_sys::mi_option_set(23 /* mi_option_arena_reserve */, 16 * 1024);
        // No extra purge delay multiplier for arenas.
        libmimalloc_sys::mi_option_set(24 /* mi_option_arena_purge_mult */, 1);
        // Collect thread heaps more frequently (every 1000 generic allocations).
        libmimalloc_sys::mi_option_set(34 /* mi_option_generic_collect */, 1000);
        // Reclaim abandoned pages on free to keep steady-state RSS bounded.
        libmimalloc_sys::mi_option_set(35 /* mi_option_page_reclaim_on_free */, 1);
        // Do not retain full small pages per size class.
        libmimalloc_sys::mi_option_set(36 /* mi_option_page_full_retain */, 0);
        // Cap abandoned page reclamation per size class (same-thread and cross-thread).
        libmimalloc_sys::mi_option_set(41 /* mi_option_page_max_reclaim */, 2);
        libmimalloc_sys::mi_option_set(42 /* mi_option_page_cross_thread_max_reclaim */, 2);
        // Disable Transparent Huge Pages to prevent 2 MiB RSS inflation.
        libmimalloc_sys::mi_option_set(43 /* mi_option_allow_thp */, 0);
        // Minimal purge granularity: 64 KiB.
        libmimalloc_sys::mi_option_set(44 /* mi_option_minimal_purge_size */, 64);
    }
}

/// `--config <path>` (or `--config=<path>`) from the command line.
///
/// ROOT FIX (security audit): the container image's CMD passes
/// `--config /etc/openproxy/config.toml`, but the binary never parsed the
/// flag: the shipped config (bind, file-based master key, DB path inside
/// the VOLUME) was silently ignored and the process fell back to defaults
/// (loopback bind, `~/.openproxy/data.db` outside the volume, env key).
fn config_path_from_args() -> Option<String> {
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        if let Some(path) = arg.strip_prefix("--config=") {
            return Some(path.to_string());
        }
        if arg == "--config" {
            return args.next();
        }
    }
    None
}

fn resolve_config_path() -> String {
    if let Some(path) = config_path_from_args() {
        return path;
    }
    env::var("OPENPROXY_CONFIG").unwrap_or_else(|_| {
        let home_cfg = env::var("HOME")
            .ok()
            .map(|h| format!("{h}/.openproxy/config.toml"));
        if let Some(ref p) = home_cfg
            && std::path::Path::new(p).exists()
        {
            p.clone()
        } else {
            "config.toml".to_string()
        }
    })
}

fn render_cli_version() -> String {
    format!("openproxy {}", env!("CARGO_PKG_VERSION"))
}

fn render_cli_help() -> String {
    format!(
        "{}\n\
Headless multi-provider LLM proxy and admin dashboard.\n\n\
USAGE:\n\
  openproxy [OPTIONS]\n\n\
OPTIONS:\n\
  -h, --help         Print this help message and exit\n\
  -V, --version      Print version information and exit\n\
      --healthcheck  Probe the configured server.bind TCP port and exit 0/1\n\n\
ENVIRONMENT:\n\
  OPENPROXY_CONFIG                 Path to config.toml (default: ./config.toml or ~/.openproxy/config.toml)\n\
  OPENPROXY_MASTER_KEY             32-byte hex or base64 key for credential encryption\n\
  OPENPROXY_SERVER__ADMIN_BIND     Optional separate host:port for /admin/* endpoints\n\
  OPENPROXY_COOLDOWN_SECS          Override target cooldown window in seconds\n\
  OPENPROXY_STORAGE__READER_COUNT  SQLite read-pool size (0..=32)\n\
  OPENPROXY_WORKER_THREADS         Tokio worker thread count (default: 4)\n\
  RUST_LOG                         Log level filter (e.g. info, debug, openproxy=debug)\n\
  NO_COLOR                         Disable ANSI color codes in text log output (https://no-color.org)",
        render_cli_version()
    )
}

fn load_server_config() -> anyhow::Result<AppConfig> {
    let config_path = resolve_config_path();
    let config = AppConfig::load_or_default(&config_path).map_err(|e| {
        anyhow::anyhow!(
            "Failed to load configuration from '{config_path}': {e}\n\
             Hint: verify TOML syntax against config.example.toml or set OPENPROXY_CONFIG=/path/to/config.toml."
        )
    })?;
    openproxy_server::telemetry::init(&config.logging)?;
    Ok(config)
}

/// Whether `bind` restricts the listener to the loopback interface.
fn is_loopback_bind(bind: &str) -> bool {
    let host = bind.rsplit_once(':').map_or(bind, |(h, _)| h);
    host == "localhost" || host.starts_with("127.") || host == "[::1]" || host == "::1"
}

async fn run_server(state: openproxy_server::state::AppState) -> anyhow::Result<()> {
    let bind_addr = state.config().server.bind.clone();
    let admin_bind = state.config().server.admin_bind.clone();
    // Security (OP-04): this binary has no TLS support — every credential
    // (admin Bearer tokens included) would travel in cleartext. Make an
    // externally-reachable bind an explicit, warned operator decision instead
    // of a silent default.
    if !is_loopback_bind(&bind_addr) {
        tracing::warn!(
            addr = %bind_addr,
            "openproxy is binding a NON-LOOPBACK interface over plain HTTP. \
             The binary has no TLS support: admin and API credentials will travel \
             unencrypted unless a TLS-terminating reverse proxy fronts this port."
        );
    }
    let listener = openproxy_server::listener::bind(&bind_addr).await.map_err(|e| {
        anyhow::anyhow!(
            "Cannot bind public listener on '{bind_addr}': {e}\n\
             Hint: check if another openproxy instance is using this port or update [server].bind in config.toml."
        )
    })?;
    tracing::info!(addr = %bind_addr, "openproxy listening");
    let admin_listener = match admin_bind {
        Some(admin_bind) => {
            let admin_listener = openproxy_server::listener::bind(&admin_bind).await.map_err(|e| {
                anyhow::anyhow!(
                    "Cannot bind admin listener on '{admin_bind}': {e}\n\
                     Hint: verify OPENPROXY_SERVER__ADMIN_BIND or [server].admin_bind is free and distinct from server.bind."
                )
            })?;
            if !is_loopback_bind(&admin_bind) {
                tracing::warn!(addr = %admin_bind, "admin listener is NON-LOOPBACK over plain HTTP; use a TLS-terminating reverse proxy");
            }
            tracing::info!(addr = %admin_bind, "openproxy admin listening");
            Some(admin_listener)
        }
        None => None,
    };
    let notrack = install_loopback_notrack(&listener, admin_listener.as_ref()).await;
    let result = if let Some(admin_listener) = admin_listener {
        serve_listeners(listener, admin_listener, state.clone()).await
    } else {
        serve_with_limits(
            listener,
            openproxy_server::router::build_router(state.clone()),
        )
        .await
    };
    if let Some(notrack) = notrack {
        notrack.remove().await;
        tracing::info!("loopback conntrack bypass removed");
    }
    state.shutdown_usage_worker().await?;
    result
}

/// Opt-in `OPENPROXY_LOOPBACK_NOTRACK`: exempt loopback traffic to our own
/// listening ports from conntrack. Never fails startup.
async fn install_loopback_notrack(
    public: &tokio::net::TcpListener,
    admin: Option<&tokio::net::TcpListener>,
) -> Option<openproxy_server::loopback_notrack::LoopbackNotrack> {
    use openproxy_server::loopback_notrack::{ENV_VAR, LoopbackNotrack, requested};
    if !requested() {
        return None;
    }
    let ports: Vec<u16> = std::iter::once(public)
        .chain(admin)
        .filter_map(|l| l.local_addr().ok().map(|a| a.port()))
        .collect();
    match LoopbackNotrack::install(&ports).await {
        Ok(guard) => {
            tracing::info!(
                table = guard.table(),
                ?ports,
                "loopback conntrack bypass installed"
            );
            Some(guard)
        }
        Err(error) => {
            tracing::warn!(%error, "{ENV_VAR} is set but the loopback conntrack bypass could not be installed; continuing with normal tracking");
            None
        }
    }
}

async fn serve_listeners(
    public: tokio::net::TcpListener,
    admin: tokio::net::TcpListener,
    state: openproxy_server::state::AppState,
) -> anyhow::Result<()> {
    let stop = openproxy_adapters::CancellationToken::new();
    let listeners = async {
        let (public_result, admin_result) = tokio::join!(
            serve_listener(
                public,
                openproxy_server::router::build_public_router(state.clone()),
                stop.clone()
            ),
            serve_listener(
                admin,
                openproxy_server::router::build_admin_listener_router(state),
                stop.clone()
            ),
        );
        public_result.and(admin_result)
    };
    tokio::pin!(listeners);
    tokio::select! {
        result = &mut listeners => result,
        signal = shutdown_signal() => {
            stop.cancel();
            let result = listeners.await;
            signal.and(result)
        }
    }
}

async fn serve_listener(
    listener: tokio::net::TcpListener,
    app: axum::Router,
    stop: openproxy_adapters::CancellationToken,
) -> anyhow::Result<()> {
    let result = serve_until_shutdown(listener, app, async {
        stop.cancelled().await;
        Ok(())
    })
    .await;
    stop.cancel();
    result
}

/// Accept loop with connection hardening (OP-13).
///
/// `axum::serve` does not expose `http1_header_read_timeout` or a connection
/// cap, so the loop drives hyper-util's auto connection builder directly —
/// the same stack `axum::serve` uses internally — adding:
///
/// - `MAX_CONNECTIONS`: a semaphore-bounded accept; excess connections are
///   closed immediately instead of accumulating tasks/FDs.
/// - `HTTP1_HEADER_READ_TIMEOUT`: sockets that never finish sending their
///   request head are dropped after 10 s (slowloris).
async fn serve_with_limits(
    listener: tokio::net::TcpListener,
    app: axum::Router,
) -> anyhow::Result<()> {
    serve_until_shutdown(listener, app, shutdown_signal()).await
}

async fn serve_until_shutdown(
    listener: tokio::net::TcpListener,
    app: axum::Router,
    signal: impl std::future::Future<Output = anyhow::Result<()>>,
) -> anyhow::Result<()> {
    let max_connections = configured_max_connections();
    let connection_slots = std::sync::Arc::new(tokio::sync::Semaphore::new(max_connections));
    let shutdown = openproxy_adapters::CancellationToken::new();
    let mut connections = tokio::task::JoinSet::new();
    tokio::pin!(signal);

    let result = loop {
        let accepted = tokio::select! {
            result = &mut signal => break result,
            result = listener.accept() => result,
            result = connections.join_next(), if !connections.is_empty() => {
                if let Some(Err(error)) = result {
                    tracing::error!(%error, "connection task failed");
                }
                continue;
            }
        };
        let (tcp, remote_addr) = match accepted {
            Ok(pair) => pair,
            Err(error) => break Err(error.into()),
        };

        // Bound concurrent connections: if all slots are taken, shed the new
        // connection instead of queuing it (unbounded task growth).
        let Ok(permit) = std::sync::Arc::clone(&connection_slots).try_acquire_owned() else {
            tracing::warn!(
                peer = %remote_addr,
                "connection limit reached ({max_connections}), dropping new connection",
            );
            drop(tcp);
            continue;
        };

        connections.spawn(serve_connection(
            tcp,
            remote_addr,
            app.clone(),
            permit,
            shutdown.clone(),
        ));
    };
    drop(listener);
    shutdown.cancel();
    while let Some(result) = connections.join_next().await {
        if let Err(error) = result {
            tracing::error!(%error, "connection task failed during shutdown");
        }
    }
    result
}

async fn serve_connection(
    tcp: tokio::net::TcpStream,
    remote_addr: std::net::SocketAddr,
    app: axum::Router,
    permit: tokio::sync::OwnedSemaphorePermit,
    stop: openproxy_adapters::CancellationToken,
) {
    use hyper_util::{
        rt::{TokioExecutor, TokioIo},
        server::conn::auto::Builder,
        service::TowerToHyperService,
    };
    use tower::{Service, ServiceExt};

    let mut make_service = app.into_make_service_with_connect_info::<std::net::SocketAddr>();
    let tower_service = make_service
        .call(remote_addr)
        .await
        .unwrap_or_else(|err| match err {})
        .map_request(|req: axum::extract::Request<_>| req.map(axum::body::Body::new));
    let hyper_service = TowerToHyperService::new(tower_service);
    let mut builder = Builder::new(TokioExecutor::new());
    builder
        .http2()
        .enable_connect_protocol()
        .initial_stream_window_size(64 * 1024)
        .initial_connection_window_size(256 * 1024)
        .max_concurrent_streams(256)
        .adaptive_window(false)
        .timer(hyper_util::rt::TokioTimer::new())
        .keep_alive_interval(std::time::Duration::from_secs(30))
        .keep_alive_timeout(std::time::Duration::from_secs(20));
    builder
        .http1()
        .max_buf_size(32 * 1024)
        .timer(hyper_util::rt::TokioTimer::new())
        .header_read_timeout(HTTP1_HEADER_READ_TIMEOUT);
    let conn = builder.serve_connection_with_upgrades(TokioIo::new(tcp), hyper_service);
    tokio::pin!(conn);
    let result = tokio::select! {
        result = &mut conn => result,
        () = stop.cancelled() => {
            conn.as_mut().graceful_shutdown();
            conn.await
        }
    };
    if let Err(error) = result {
        tracing::debug!(%error, "connection error");
    }
    drop(permit);
}

async fn shutdown_signal() -> anyhow::Result<()> {
    #[cfg(unix)]
    {
        let mut terminate =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        tokio::select! {
            result = tokio::signal::ctrl_c() => result?,
            _ = terminate.recv() => {}
        }
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await?;
    Ok(())
}

fn main() -> anyhow::Result<()> {
    #[cfg(feature = "laya-engine")]
    if std::env::args().nth(1).as_deref() == Some("--laya-worker") {
        return openproxy_adapters::laya_engine::run_worker().map_err(Into::into);
    }
    #[cfg(feature = "embed-engine")]
    if std::env::args().nth(1).as_deref() == Some("--embed-worker") {
        return openproxy_adapters::embed_engine::run_worker().map_err(Into::into);
    }
    if std::env::args().skip(1).any(|a| a == "-h" || a == "--help") {
        println!("{}", render_cli_help());
        return Ok(());
    }
    if std::env::args()
        .skip(1)
        .any(|a| a == "-V" || a == "--version")
    {
        println!("{}", render_cli_version());
        return Ok(());
    }
    // Healthcheck mode (OP-23): distroless containers have no shell, wget or
    // curl, so the image's HEALTHCHECK invokes the binary itself. This runs a
    // TCP connect against the configured bind address and exits 0/1 — usable
    // by Docker/Kubernetes without any extra tooling in the image.
    if std::env::args().any(|a| a == "--healthcheck") {
        let config_path = resolve_config_path();
        let config = AppConfig::load_or_default(&config_path)?;
        let bind = config.server.bind;
        let addr = bind
            .parse::<std::net::SocketAddr>()
            .or_else(|_| {
                // Bind strings like "localhost:8787" need DNS; try the
                // canonical loopback form as a fallback.
                bind.replacen("localhost", "127.0.0.1", 1)
                    .parse::<std::net::SocketAddr>()
            })
            .map_err(|e| anyhow::anyhow!("invalid bind address {bind:?}: {e}"))?;
        match std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_secs(3)) {
            Ok(_) => Ok(()),
            Err(e) => anyhow::bail!(
                "healthcheck: cannot connect to {addr}: {e} (is openproxy running on {bind}?)"
            ),
        }
    } else {
        run_main()
    }
}

fn run_main() -> anyhow::Result<()> {
    // 0. Programmatic allocator configuration: tune mimalloc before telemetry,
    //    the Tokio runtime, or any DB connection exists.
    configure_allocator();

    // 1. rustls crypto provider. Mandatory since rustls 0.23: without it the
    //    first upstream TLS handshake panics with `Could not automatically
    //    determine the process-level CryptoProvider`. `ring` is pure-Rust and
    //    transitively available; `aws-lc-rs` is also pulled in by
    //    `UpstreamClient`. `install_default` is idempotent, so a second call in
    //    the same process is a no-op.
    openproxy_core::install_rustls_crypto_provider();

    let mut builder = tokio::runtime::Builder::new_multi_thread();
    builder.enable_all();
    if let Ok(threads_str) = env::var("OPENPROXY_WORKER_THREADS") {
        if let Ok(threads) = threads_str.parse::<usize>()
            && threads > 0
        {
            builder.worker_threads(threads);
        }
    } else {
        // Default to 4 worker threads for balanced concurrency without allocating
        // 16-32 thread stacks and thread-local mimalloc pools.
        builder.worker_threads(4);
    }
    // Security/robustness (audit H-11): a full pipeline request (adapter +
    // bridge + decision + streaming translation, awaited into each other)
    // peaks at ~2 MiB of stack in DEBUG builds, because unoptimized async
    // frames never merge. `std::thread`'s default stack for tokio workers
    // is exactly 2 MiB, so every worker thread sat precisely on the
    // overflow edge: one more nesting level (or a debug deployment) and a
    // request would SIGSEGV the worker with "has overflowed its stack".
    // Measured peak: 2.05 MiB (the same body the e2e tests run); 16 MiB
    // leaves an order of magnitude of headroom. The stack is reserved
    // address space — pages are only committed as the pipeline actually
    // descends, so the cost of the extra headroom is virtual memory, not
    // RSS.
    builder.max_blocking_threads(16);
    builder.thread_keep_alive(std::time::Duration::from_secs(2));
    #[cfg(debug_assertions)]
    builder.thread_stack_size(16 * 1024 * 1024);
    #[cfg(not(debug_assertions))]
    builder.thread_stack_size(4 * 1024 * 1024);
    let runtime = builder.build()?;

    runtime.block_on(async {
        let config = load_server_config()?;
        let state =
            tokio::task::spawn_blocking(move || openproxy_server::state::AppState::new(config))
                .await??;

        #[cfg(feature = "laya-engine")]
        {
            let pool = std::sync::Arc::clone(state.db_pool());
            tokio::task::spawn_blocking(move || {
                let conn = pool.writer();
                let is_laya_active = openproxy_core::providers::get(
                    &conn,
                    &openproxy_types::ProviderId::new("laya"),
                )
                .is_ok_and(|p_opt| p_opt.is_some_and(|p| p.active));
                if is_laya_active {
                    openproxy_adapters::laya_engine::spawn_init_background();
                } else {
                    openproxy_adapters::laya_engine::shutdown();
                }
            })
            .await?;
        }

        // Same lazy gate for the native embeddings engine: the provider row is
        // the switch, nothing is downloaded or loaded at boot.
        #[cfg(feature = "embed-engine")]
        {
            let pool = std::sync::Arc::clone(state.db_pool());
            tokio::task::spawn_blocking(move || {
                let conn = pool.writer();
                let is_embed_active = openproxy_core::providers::get(
                    &conn,
                    &openproxy_types::ProviderId::new("embeddinggemma"),
                )
                .is_ok_and(|p_opt| p_opt.is_some_and(|p| p.active));
                if is_embed_active {
                    openproxy_adapters::embed_engine::spawn_init_background();
                } else {
                    openproxy_adapters::embed_engine::shutdown();
                }
            })
            .await?;
        }

        unsafe {
            libmimalloc_sys::mi_collect(true);
        }
        let result = run_server(state).await;
        #[cfg(feature = "laya-engine")]
        openproxy_adapters::laya_engine::shutdown();
        #[cfg(feature = "embed-engine")]
        openproxy_adapters::embed_engine::shutdown();
        result
    })
}

#[cfg(test)]
#[path = "../tests/unit/bin_main.rs"]
mod tests;
