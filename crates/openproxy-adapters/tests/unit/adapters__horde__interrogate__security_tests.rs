use super::*;

#[test]
fn valid_horde_job_ids_are_strictly_bounded_segments() {
    assert!(is_valid_horde_job_id(
        "a1b2c3d4-e5f6-7890-abcd-ef1234567890"
    ));
    assert!(is_valid_horde_job_id("job_123-ABC"));
    assert!(!is_valid_horde_job_id(""));
    assert!(!is_valid_horde_job_id(&"a".repeat(129)));
    assert!(!is_valid_horde_job_id("../admin"));
    assert!(!is_valid_horde_job_id("abc/def"));
    assert!(!is_valid_horde_job_id("abc?foo=1"));
    assert!(!is_valid_horde_job_id("abc#frag"));
    assert!(!is_valid_horde_job_id("abc def"));
}

#[tokio::test]
async fn poll_interrogate_job_rejects_unsafe_job_id() {
    let client = Arc::new(crate::upstream::UpstreamClient::new());
    let err = poll_interrogate_job(
        &client,
        "https://aihorde.net/api/v2",
        "0000000000",
        "../evil?x=1",
        CancellationToken::new(),
    )
    .await
    .expect_err("unsafe job_id must be rejected");
    assert!(matches!(err, CoreError::Validation(_)));
}

#[tokio::test]
async fn submit_interrogate_job_rejects_traversal_id_from_upstream() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let mock = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.expect("accept");
        let mut req_buf = [0u8; 1024];
        let _ = sock.read(&mut req_buf).await;
        let body = r#"{"id":"../evil"}"#;
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = sock.write_all(resp.as_bytes()).await;
    });

    let client = Arc::new(crate::upstream::UpstreamClient::new());
    let err = submit_interrogate_job(
        &client,
        &format!("http://{addr}"),
        "0000000000",
        "https://example.com/img.png",
        CancellationToken::new(),
    )
    .await
    .expect_err("traversal job ID from upstream must be rejected");
    assert!(
        matches!(err, CoreError::UpstreamConnection(ref m) if m.contains("invalid job ID")),
        "got {err:?}"
    );
    mock.await.expect("mock");
}

#[tokio::test]
async fn cancel_interrogate_job_refuses_unsafe_id_without_sending_delete() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let client = Arc::new(crate::upstream::UpstreamClient::new());

    cancel_interrogate_job(
        &client,
        &format!("http://{addr}"),
        "../evil?x=1",
        "0000000000",
    )
    .await;

    let accepted =
        tokio::time::timeout(std::time::Duration::from_millis(100), listener.accept()).await;
    assert!(
        accepted.is_err(),
        "cancel_interrogate_job must not connect or send DELETE for invalid job_id"
    );
}
