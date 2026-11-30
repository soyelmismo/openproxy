use super::*;
use axum::http::{HeaderMap, HeaderValue};

#[test]
fn h2c_detected_case_insensitively() {
    assert!(is_h2c_upgrade(&["h2c"]));
    assert!(is_h2c_upgrade(&["H2C"]));
    assert!(is_h2c_upgrade(&["  h2c  "]));
    assert!(is_h2c_upgrade(&["websocket, h2c"]));
}

#[test]
fn websocket_and_other_targets_not_detected() {
    assert!(!is_h2c_upgrade(&["websocket"]));
    assert!(!is_h2c_upgrade(&["HTTP/2.0"]));
    assert!(!is_h2c_upgrade(&[]));
}

#[test]
fn connection_tokens_downgraded_to_close() {
    assert_eq!(
        cleaned_connection_tokens("Upgrade, HTTP2-Settings").as_deref(),
        Some("close")
    );
    assert_eq!(
        cleaned_connection_tokens("keep-alive").as_deref(),
        Some("keep-alive, close")
    );
    assert_eq!(
        cleaned_connection_tokens("Upgrade").as_deref(),
        Some("close")
    );
    assert_eq!(cleaned_connection_tokens("close").as_deref(), Some("close"));
}

/// Router wired exactly like production (`from_fn` layer) whose handler
/// echoes the upgrade-relevant request headers back as response headers,
/// so `oneshot` assertions see the post-middleware state.
fn echo_router() -> axum::Router {
    axum::Router::new()
        .route(
            "/echo",
            axum::routing::any(|req: Request| async move {
                let mut response = axum::response::Response::new(axum::body::Body::empty());
                for (name, value) in req.headers() {
                    if matches!(name.as_str(), "upgrade" | "connection" | "http2-settings")
                        && let Ok(value) = axum::http::HeaderValue::from_bytes(value.as_bytes())
                    {
                        response.headers_mut().append(name, value);
                    }
                }
                response
            }),
        )
        .layer(axum::middleware::from_fn(super::h2c_downgrade))
}

async fn echoed_headers(request: axum::http::Request<axum::body::Body>) -> HeaderMap {
    use tower::ServiceExt as _;
    echo_router()
        .oneshot(request)
        .await
        .unwrap()
        .headers()
        .clone()
}

#[tokio::test]
async fn h2c_request_has_upgrade_headers_stripped() {
    let seen = echoed_headers(
        Request::builder()
            .method(axum::http::Method::POST)
            .uri("/echo")
            .header("upgrade", "h2c")
            .header("http2-settings", "AAMAAABkAARAAAAAAAIAAAAA")
            .header("connection", "Upgrade, HTTP2-Settings")
            .body(axum::body::Body::empty())
            .unwrap(),
    )
    .await;

    assert!(!seen.contains_key(axum::http::header::UPGRADE));
    assert!(!seen.contains_key("http2-settings"));
    assert_eq!(
        seen.get(axum::http::header::CONNECTION).unwrap(),
        HeaderValue::from_static("close")
    );
}

#[tokio::test]
async fn h2c_connection_keeps_other_tokens_and_appends_close() {
    let seen = echoed_headers(
        Request::builder()
            .uri("/echo")
            .header("upgrade", "h2c")
            .header("connection", "keep-alive")
            .body(axum::body::Body::empty())
            .unwrap(),
    )
    .await;

    assert!(!seen.contains_key(axum::http::header::UPGRADE));
    assert_eq!(
        seen.get(axum::http::header::CONNECTION).unwrap(),
        HeaderValue::from_static("keep-alive, close")
    );
}

#[tokio::test]
async fn websocket_upgrade_passes_through_untouched() {
    let seen = echoed_headers(
        Request::builder()
            .uri("/echo")
            .header("upgrade", "websocket")
            .header("connection", "Upgrade")
            .body(axum::body::Body::empty())
            .unwrap(),
    )
    .await;

    assert_eq!(
        seen.get(axum::http::header::UPGRADE).unwrap(),
        HeaderValue::from_static("websocket")
    );
    assert_eq!(
        seen.get(axum::http::header::CONNECTION).unwrap(),
        HeaderValue::from_static("Upgrade")
    );
}

#[tokio::test]
async fn plain_request_untouched() {
    let seen = echoed_headers(
        Request::builder()
            .uri("/echo")
            .body(axum::body::Body::empty())
            .unwrap(),
    )
    .await;

    assert!(!seen.contains_key(axum::http::header::UPGRADE));
    assert!(!seen.contains_key(axum::http::header::CONNECTION));
}
