use super::*;

#[tokio::test]
async fn shared_stop_closes_both_hardened_listeners() {
    let public = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let admin = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let public_addr = public.local_addr().unwrap();
    let admin_addr = admin.local_addr().unwrap();
    let stop = openproxy_adapters::CancellationToken::new();
    let public_task = tokio::spawn(serve_listener(public, axum::Router::new(), stop.clone()));
    let admin_task = tokio::spawn(serve_listener(admin, axum::Router::new(), stop.clone()));
    stop.cancel();
    let (public_result, admin_result) =
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(public_task, admin_task)
        })
        .await
        .unwrap();
    public_result.unwrap().unwrap();
    admin_result.unwrap().unwrap();
    assert!(tokio::net::TcpStream::connect(public_addr).await.is_err());
    assert!(tokio::net::TcpStream::connect(admin_addr).await.is_err());
}

#[tokio::test]
async fn shutdown_finishes_an_inflight_response() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let started = std::sync::Arc::new(tokio::sync::Notify::new());
    let finish = std::sync::Arc::new(tokio::sync::Notify::new());
    let app = axum::Router::new().route(
        "/slow",
        axum::routing::get({
            let started = std::sync::Arc::clone(&started);
            let finish = std::sync::Arc::clone(&finish);
            move || {
                let started = std::sync::Arc::clone(&started);
                let finish = std::sync::Arc::clone(&finish);
                async move {
                    started.notify_one();
                    finish.notified().await;
                    "finished"
                }
            }
        }),
    );
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(serve_until_shutdown(listener, app, async move {
        stopped.await?;
        Ok(())
    }));
    let mut client = tokio::net::TcpStream::connect(addr).await.unwrap();
    client
        .write_all(b"GET /slow HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    started.notified().await;
    stop.send(()).unwrap();
    tokio::task::yield_now().await;
    assert!(!server.is_finished());
    finish.notify_one();
    let mut response = String::new();
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        client.read_to_string(&mut response),
    )
    .await
    .unwrap()
    .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(5), server)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(response.starts_with("HTTP/1.1 200"));
    assert!(response.ends_with("finished"));
    assert!(tokio::net::TcpStream::connect(addr).await.is_err());
}

#[test]
fn test_allocator_options_configured() {
    configure_allocator();
    unsafe {
        assert_eq!(libmimalloc_sys::mi_option_get(27), 1);
        assert_eq!(libmimalloc_sys::mi_option_get(15), 10);
        assert_eq!(libmimalloc_sys::mi_option_get(4), 0);
        assert_eq!(libmimalloc_sys::mi_option_get(3), 0);
        assert_eq!(libmimalloc_sys::mi_option_get(23), 64 * 1024);
        assert_eq!(libmimalloc_sys::mi_option_get(12), 1);
    }
    assert_eq!(std::env::var("MIMALLOC_DISALLOW_ARENA_ALLOC").unwrap(), "1");
    assert_eq!(std::env::var("MIMALLOC_PURGE_DELAY").unwrap(), "10");
    assert_eq!(std::env::var("MIMALLOC_ARENA_EAGER_COMMIT").unwrap(), "0");
    assert_eq!(std::env::var("MIMALLOC_EAGER_COMMIT").unwrap(), "0");
    assert_eq!(std::env::var("MIMALLOC_ARENA_RESERVE").unwrap(), "65536");
    assert_eq!(std::env::var("MIMALLOC_ABANDONED_PAGE_PURGE").unwrap(), "1");
}

#[test]
fn cli_help_and_version_include_essential_ergonomics() {
    let version = render_cli_version();
    assert!(version.starts_with("openproxy "));
    let help = render_cli_help();
    assert!(help.contains("--help"));
    assert!(help.contains("--version"));
    assert!(help.contains("--healthcheck"));
    assert!(help.contains("OPENPROXY_CONFIG"));
    assert!(help.contains("NO_COLOR"));
}
