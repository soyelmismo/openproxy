#[tokio::test]
async fn binds_ephemeral_loopback_port() {
    let listener = super::bind("127.0.0.1:0").await.unwrap();
    assert_ne!(listener.local_addr().unwrap().port(), 0);
}

#[tokio::test]
async fn rejects_port_already_in_use() {
    let first = super::bind("127.0.0.1:0").await.unwrap();
    let taken = first.local_addr().unwrap().to_string();
    assert!(super::bind(&taken).await.is_err());
}
