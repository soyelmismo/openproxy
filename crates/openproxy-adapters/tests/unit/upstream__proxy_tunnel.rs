use super::*;

#[tokio::test]
async fn socks5_password_auth_uses_decoded_credentials() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("proxy address");
    let mock = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("accept");
        let mut greeting = [0; 3];
        stream.read_exact(&mut greeting).await.expect("greeting");
        assert_eq!(greeting, [5, 1, 2]);
        stream.write_all(&[5, 2]).await.expect("choose auth");
        let mut credentials = [0; 9];
        stream
            .read_exact(&mut credentials)
            .await
            .expect("credentials");
        assert_eq!(&credentials, b"\x01\x03u:x\x03p@x");
        stream.write_all(&[1, 0]).await.expect("auth ok");
        let expected = socks5_build_connect_req("example.com", 443).expect("fixture");
        let mut request = vec![0; expected.len()];
        stream.read_exact(&mut request).await.expect("request");
        assert_eq!(request, expected);
        stream
            .write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0])
            .await
            .expect("connected");
    });
    let proxy = parse_proxy_url(&format!("socks5h://u%3Ax:p%40x@{addr}")).expect("valid proxy URL");
    let stream = TcpStream::connect(addr).await.expect("connect");
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        run_proxy_tunnel(stream, &proxy, "example.com", 443),
    )
    .await
    .expect("deadline")
    .expect("tunnel established");
    mock.await.expect("fixture");
    assert_eq!(
        parse_proxy_url("http://[2001:db8::1]:3128")
            .expect("ipv6")
            .host,
        "2001:db8::1"
    );
}

#[test]
fn test_parse_proxy_url_valid() {
    let proxy = parse_proxy_url("http://user:pass@127.0.0.1:8080").expect("valid url");
    assert_eq!(proxy.scheme, "http");
    assert_eq!(proxy.host, "127.0.0.1");
    assert_eq!(proxy.port, 8080);
    assert_eq!(proxy.auth, Some(("user".into(), Some("pass".into()))));

    let proxy_socks = parse_proxy_url("socks5://localhost:1080").expect("valid url");
    assert_eq!(proxy_socks.scheme, "socks5");
    assert_eq!(proxy_socks.host, "localhost");
    assert_eq!(proxy_socks.port, 1080);
    assert!(proxy_socks.auth.is_none());
}

#[test]
fn test_parse_proxy_url_invalid() {
    assert!(parse_proxy_url("invalid-url").is_err());
    assert!(parse_proxy_url("http://").is_err());
    assert!(parse_proxy_url("http://localhost").is_err()); // missing port
}

#[test]
fn test_socks5_build_connect_req_ipv4() {
    let req = socks5_build_connect_req("127.0.0.1", 8080).unwrap();
    assert_eq!(req, vec![0x05, 0x01, 0x00, 0x01, 127, 0, 0, 1, 0x1f, 0x90]);
}

#[test]
fn test_socks5_build_connect_req_ipv6() {
    let req = socks5_build_connect_req("::1", 8080).unwrap();
    let mut expected = vec![0x05, 0x01, 0x00, 0x04];
    expected.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]);
    expected.extend_from_slice(&[0x1f, 0x90]);
    assert_eq!(req, expected);
}

#[test]
fn test_socks5_build_connect_req_domain() {
    let req = socks5_build_connect_req("example.com", 80).unwrap();
    let mut expected = vec![0x05, 0x01, 0x00, 0x03, 11];
    expected.extend_from_slice(b"example.com");
    expected.extend_from_slice(&[0x00, 0x50]);
    assert_eq!(req, expected);
}

#[test]
fn test_tunnel_dest_host_and_status_validation() {
    assert!(socks5_build_connect_req(&"a".repeat(256), 80).is_err());
    assert!(socks5_build_connect_req("bad\r\nhost", 80).is_err());
    assert!(is_http_connect_status_200(
        "HTTP/1.1 200 Connection established"
    ));
    assert!(!is_http_connect_status_200(
        "HTTP/1.1 502 Bad Gateway (200 ms)"
    ));
}

#[test]
fn validate_tunnel_dest_host_enforces_strict_host_allowlist() {
    assert!(validate_tunnel_dest_host("api.example.com").is_ok());
    assert!(validate_tunnel_dest_host("localhost").is_ok());
    assert!(validate_tunnel_dest_host("1.1.1.1").is_ok());
    assert!(validate_tunnel_dest_host("2001:db8::1").is_ok());
    assert!(validate_tunnel_dest_host("[2001:db8::1]").is_ok());
    assert!(validate_tunnel_dest_host("").is_err());
    assert!(validate_tunnel_dest_host("evil.com:8080").is_err());
    assert!(validate_tunnel_dest_host("user@evil.com").is_err());
    assert!(validate_tunnel_dest_host("evil.com/path").is_err());
    assert!(validate_tunnel_dest_host("evil.com?q=1").is_err());
    assert!(validate_tunnel_dest_host("evil.com#frag").is_err());
    assert!(validate_tunnel_dest_host("evil.com%2f").is_err());
    assert!(validate_tunnel_dest_host("evil.com\\path").is_err());
    assert!(validate_tunnel_dest_host("evil.com HTTP/1.1").is_err());
    assert!(validate_tunnel_dest_host("evil.com\tfoo").is_err());
    assert!(validate_tunnel_dest_host("evil.com\r\nX-Inject: 1").is_err());
    assert!(validate_tunnel_dest_host("evil.com\0").is_err());
    assert!(validate_tunnel_dest_host("evil.com\x7f").is_err());
    assert!(validate_tunnel_dest_host("evil.com\u{00a0}").is_err());
    assert!(validate_tunnel_dest_host("-bad.example.com").is_err());
}

#[tokio::test]
async fn http_connect_tunnel_formats_ipv6_and_basic_auth() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let mock = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.expect("accept");
        let mut buf = vec![0u8; 512];
        let n = sock.read(&mut buf).await.expect("read");
        let req = String::from_utf8_lossy(&buf[..n]).into_owned();
        assert!(
            req.starts_with("CONNECT [2001:db8::1]:443 HTTP/1.1\r\n"),
            "unexpected request line: {req}"
        );
        assert!(
            req.contains("\r\nHost: [2001:db8::1]:443\r\n"),
            "missing bracketed Host header: {req}"
        );
        assert!(
            req.contains("\r\nProxy-Authorization: Basic dXNlcjpwYXNz\r\n"),
            "missing Basic auth header: {req}"
        );
        sock.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .await
            .expect("write 200");
    });
    let proxy = parse_proxy_url(&format!("http://user:pass@{addr}")).expect("proxy");
    let stream = TcpStream::connect(addr).await.expect("connect");
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        http_connect_tunnel(stream, &proxy, "2001:db8::1", 443),
    )
    .await
    .expect("deadline")
    .expect("tunnel ok");
    mock.await.expect("mock");
}

#[tokio::test]
async fn http_connect_tunnel_rejects_407_malformed_and_oversized_headers() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let cases: Vec<(Vec<u8>, &str)> = vec![
        (
            b"HTTP/1.1 407 Proxy Authentication Required\r\n\r\n".to_vec(),
            "407",
        ),
        (b"GARBAGE\r\n\r\n".to_vec(), "error"),
        (vec![b'A'; 8200], "too long"),
    ];
    for (response, expected_substr) in cases {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr");
        let mock = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.expect("accept");
            let mut req_buf = [0u8; 512];
            let _ = sock.read(&mut req_buf).await;
            let _ = sock.write_all(&response).await;
        });
        let proxy = parse_proxy_url(&format!("http://{addr}")).expect("proxy");
        let stream = TcpStream::connect(addr).await.expect("connect");
        let err = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            http_connect_tunnel(stream, &proxy, "api.example.com", 443),
        )
        .await
        .expect("deadline")
        .expect_err("must reject invalid CONNECT response");
        assert!(
            err.to_string().contains(expected_substr),
            "expected '{expected_substr}' in '{err}'"
        );
        mock.await.expect("mock");
    }
}

#[tokio::test]
async fn http_connect_tunnel_rejects_malicious_host_before_writing() {
    use tokio::io::AsyncReadExt;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let mock = tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.expect("accept");
        let mut buf = [0u8; 64];
        let n = sock.read(&mut buf).await.expect("read");
        assert_eq!(
            n, 0,
            "proxy must receive zero bytes for malicious dest_host"
        );
    });
    let proxy = parse_proxy_url(&format!("http://{addr}")).expect("proxy");
    let stream = TcpStream::connect(addr).await.expect("connect");
    let res = http_connect_tunnel(stream, &proxy, "evil.com:8080\r\nX-Inject: 1", 443).await;
    assert!(res.is_err());
    drop(res);
    mock.await.expect("mock");
}
