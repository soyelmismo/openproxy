use super::*;
use axum::Router;
use axum::http::{HeaderMap, StatusCode};
use axum::routing::get;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::net::TcpListener;

#[tokio::test]
async fn call_codex_with_refresh_retries_once_on_401_and_403_and_parses_200() {
    for reject_status in [StatusCode::UNAUTHORIZED, StatusCode::FORBIDDEN] {
        let calls = Arc::new(AtomicUsize::new(0));
        let calls_handler = Arc::clone(&calls);
        let app = Router::new().route(
            "/resets",
            get(move |headers: HeaderMap| {
                let calls = Arc::clone(&calls_handler);
                async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    let auth = headers
                        .get(http::header::AUTHORIZATION)
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("");
                    if auth == "Bearer fresh-token" {
                        (
                            StatusCode::OK,
                            r#"{"credits":[{"id":"c-1","status":"available"}],"available_count":1}"#,
                        )
                    } else {
                        (reject_status, r#"{"error":"expired"}"#)
                    }
                }
            }),
        );

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let client = UpstreamClient::new();
        let cancel = CancellationToken::new();
        let mut ctx = AccountCodexContext {
            access_token: "stale-token".into(),
            refresh_token: Some("rt-123".into()),
            provider_specific: None,
        };
        let refresh_calls = Arc::new(AtomicUsize::new(0));
        let rc = Arc::clone(&refresh_calls);

        let resp = call_codex_with_refresh_using(
            &client,
            &mut ctx,
            &cancel,
            |token, _| {
                let mut req =
                    UpstreamRequest::get(format!("http://{addr}/resets")).with_bearer(token);
                req.allow_loopback = true;
                req
            },
            |rt| {
                assert_eq!(rt, "rt-123");
                rc.fetch_add(1, Ordering::SeqCst);
                async { Ok("fresh-token".to_string()) }
            },
        )
        .await
        .expect("call_codex_with_refresh_using");

        let (credits, available) = parse_reset_credits_response(resp)
            .await
            .expect("parsed 200 after retry");
        assert_eq!(available, 1);
        assert_eq!(credits[0].id, "c-1");
        assert_eq!(ctx.access_token, "fresh-token");
        assert_eq!(refresh_calls.load(Ordering::SeqCst), 1);
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }
}

#[tokio::test]
async fn parse_reset_credits_response_propagates_non_2xx_upstream_error() {
    let app = Router::new().route(
        "/err",
        get(|| async { (StatusCode::INTERNAL_SERVER_ERROR, r#"{"error":"boom"}"#) }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let client = UpstreamClient::new();
    let cancel = CancellationToken::new();
    let mut ctx = AccountCodexContext {
        access_token: "tok".into(),
        refresh_token: None,
        provider_specific: None,
    };
    let resp = call_codex_with_refresh_using(
        &client,
        &mut ctx,
        &cancel,
        |token, _| {
            let mut req = UpstreamRequest::get(format!("http://{addr}/err")).with_bearer(token);
            req.allow_loopback = true;
            req
        },
        |_| async { panic!("must not refresh on 500") },
    )
    .await
    .expect("http response");

    let err = parse_reset_credits_response(resp)
        .await
        .expect_err("500 must map to error");
    assert_eq!(err.http_status(), 500);
}
