use super::*;
use axum::body::Body;
use axum::http::{Response, StatusCode};
use bytes::Bytes;
use http_body_util::Empty;

fn large_body() -> Body {
    Body::from(vec![b'a'; 1024])
}

#[test]
fn test_sse_strict_bypass() {
    let predicate = TransportCompressionPredicate;
    let response = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream; charset=utf-8")
        .body(large_body())
        .unwrap();

    assert!(!predicate.should_compress(&response));
}

#[test]
fn test_json_compressed() {
    let predicate = TransportCompressionPredicate;
    let response = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .body(large_body())
        .unwrap();

    assert!(predicate.should_compress(&response));
}

#[test]
fn test_small_body_bypass() {
    let predicate = TransportCompressionPredicate;
    let response = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Empty::<Bytes>::new())
        .unwrap();

    assert!(!predicate.should_compress(&response));
}

#[test]
fn test_static_assets_compressed() {
    let predicate = TransportCompressionPredicate;

    let mime_types = [
        "text/html; charset=utf-8",
        "text/css",
        "application/javascript",
        "text/javascript",
        "image/svg+xml",
        "application/wasm",
        "font/woff2",
    ];

    for mime in mime_types {
        let response = Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, mime)
            .body(large_body())
            .unwrap();

        assert!(
            predicate.should_compress(&response),
            "Expected {mime} to be compressed"
        );
    }
}

#[test]
fn test_already_encoded_bypass() {
    let predicate = TransportCompressionPredicate;
    let response = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CONTENT_ENCODING, "gzip")
        .body(large_body())
        .unwrap();

    assert!(!predicate.should_compress(&response));
}
