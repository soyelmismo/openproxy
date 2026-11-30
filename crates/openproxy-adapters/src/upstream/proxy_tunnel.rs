use std::io;
use tokio::net::TcpStream;

#[derive(Clone)]
pub(crate) struct ProxyConfig {
    pub(crate) scheme: String,
    pub(crate) host: String,
    pub(crate) port: u16,
    pub(crate) auth: Option<(String, Option<String>)>,
}

type ProxyAuth = Option<(String, Option<String>)>;

fn extract_proxy_auth(uri: &http::Uri, scheme: &str) -> Result<ProxyAuth, String> {
    use openproxy_types::proxy_endpoint::{decode_userinfo, valid_auth};
    let Some((raw, _)) = uri.authority().and_then(|a| a.as_str().split_once('@')) else {
        return Ok(None);
    };
    let invalid = || "Invalid proxy credentials".to_string();
    let (user, pass) = raw
        .split_once(':')
        .map_or((raw, None), |(u, p)| (u, Some(p)));
    let user = decode_userinfo(user).ok_or_else(invalid)?;
    let pass = match pass {
        Some(p) => Some(decode_userinfo(p).ok_or_else(invalid)?),
        None => None,
    };
    if !valid_auth(scheme, Some(&user), pass.as_deref()) {
        return Err(invalid());
    }
    Ok(Some((user, pass)))
}

pub(crate) fn parse_proxy_url(url: &str) -> Result<ProxyConfig, String> {
    let uri: http::Uri = url
        .parse()
        .map_err(|e: http::uri::InvalidUri| format!("Invalid proxy URL: {e}"))?;
    use openproxy_types::proxy_endpoint::{canonical_host, canonical_scheme};
    let scheme = uri
        .scheme_str()
        .and_then(canonical_scheme)
        .ok_or_else(|| "Missing or unsupported proxy scheme".to_string())?
        .to_string();
    let host = uri
        .host()
        .and_then(canonical_host)
        .ok_or_else(|| "Invalid proxy host".to_string())?;
    let port = uri
        .port_u16()
        .filter(|p| *p != 0)
        .ok_or_else(|| "Invalid or missing proxy port".to_string())?;
    let auth = extract_proxy_auth(&uri, &scheme)?;

    Ok(ProxyConfig {
        scheme,
        host,
        port,
        auth,
    })
}

fn is_valid_dns_hostname(host: &str) -> bool {
    let host = host.strip_suffix('.').unwrap_or(host);
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    host.split('.').all(|label| {
        let bytes = label.as_bytes();
        !bytes.is_empty()
            && bytes.len() <= 63
            && bytes[0] != b'-'
            && bytes[bytes.len() - 1] != b'-'
            && bytes
                .iter()
                .all(|b| b.is_ascii_alphanumeric() || *b == b'-')
    })
}

fn validate_tunnel_dest_host(dest_host: &str) -> io::Result<()> {
    let dest_host_bytes = dest_host.as_bytes();
    if dest_host_bytes.is_empty() || dest_host_bytes.len() > 255 {
        return Err(io::Error::other(
            "proxy destination host length must be 1..=255 bytes",
        ));
    }
    if dest_host.parse::<std::net::Ipv4Addr>().is_ok()
        || dest_host.parse::<std::net::Ipv6Addr>().is_ok()
    {
        return Ok(());
    }
    if let Some(inner) = dest_host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        && inner.parse::<std::net::Ipv6Addr>().is_ok()
    {
        return Ok(());
    }
    if is_valid_dns_hostname(dest_host) {
        return Ok(());
    }
    Err(io::Error::other(
        "proxy destination host is not a valid IP literal or ASCII DNS hostname",
    ))
}

fn socks5_build_connect_req(dest_host: &str, dest_port: u16) -> io::Result<Vec<u8>> {
    validate_tunnel_dest_host(dest_host)?;
    let dest_host_bytes = dest_host.as_bytes();
    if let Ok(ip) = dest_host.parse::<std::net::Ipv4Addr>() {
        let mut req = Vec::with_capacity(10);
        req.extend_from_slice(&[0x05, 0x01, 0x00, 0x01]);
        req.extend_from_slice(&ip.octets());
        req.extend_from_slice(&dest_port.to_be_bytes());
        Ok(req)
    } else if let Ok(ip) = dest_host.parse::<std::net::Ipv6Addr>() {
        let mut req = Vec::with_capacity(22);
        req.extend_from_slice(&[0x05, 0x01, 0x00, 0x04]);
        req.extend_from_slice(&ip.octets());
        req.extend_from_slice(&dest_port.to_be_bytes());
        Ok(req)
    } else {
        let host_len = u8::try_from(dest_host_bytes.len())
            .map_err(|_| io::Error::other("SOCKS5 domain exceeds 255 bytes"))?;
        let mut req = Vec::with_capacity(7 + dest_host_bytes.len());
        req.extend_from_slice(&[0x05, 0x01, 0x00, 0x03, host_len]);
        req.extend(dest_host_bytes);
        req.extend_from_slice(&dest_port.to_be_bytes());
        Ok(req)
    }
}

async fn socks5_tunnel(
    mut stream: TcpStream,
    dest_host: &str,
    dest_port: u16,
    credentials: Option<(&str, &str)>,
) -> Result<TcpStream, Box<dyn std::error::Error + Send + Sync>> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let req = socks5_build_connect_req(dest_host, dest_port)?;
    let method = if credentials.is_some() { 0x02 } else { 0x00 };
    stream.write_all(&[0x05, 0x01, method]).await?;
    let mut resp = [0u8; 2];
    stream.read_exact(&mut resp).await?;
    if resp != [0x05, method] {
        return Err(io::Error::other("Proxy authentication: SOCKS5 method rejected").into());
    }
    if let Some((user, pass)) = credentials {
        let mut auth = Vec::with_capacity(3 + user.len() + pass.len());
        auth.extend([1, u8::try_from(user.len())?]);
        auth.extend(user.bytes());
        auth.push(u8::try_from(pass.len())?);
        auth.extend(pass.bytes());
        stream.write_all(&auth).await?;
        stream.read_exact(&mut resp).await?;
        if resp != [1, 0] {
            return Err(
                io::Error::other("Proxy authentication: SOCKS5 credentials rejected").into(),
            );
        }
    }

    stream.write_all(&req).await?;

    let mut reply = [0u8; 4];
    stream.read_exact(&mut reply).await?;
    if reply[0] != 0x05 || reply[1] != 0x00 {
        return Err(io::Error::other(format!("SOCKS5 connect failed: code={}", reply[1])).into());
    }

    match reply[3] {
        0x01 => {
            let mut addr = [0u8; 4 + 2];
            stream.read_exact(&mut addr).await?;
        }
        0x03 => {
            let mut len = [0u8; 1];
            stream.read_exact(&mut len).await?;
            let mut domain = vec![0u8; len[0] as usize + 2];
            stream.read_exact(&mut domain).await?;
        }
        0x04 => {
            let mut addr = [0u8; 16 + 2];
            stream.read_exact(&mut addr).await?;
        }
        _ => return Err(io::Error::other("SOCKS5 invalid atyp").into()),
    }

    Ok(stream)
}

async fn socks4_tunnel(
    mut stream: TcpStream,
    dest_host: &str,
    dest_port: u16,
    user: Option<&str>,
) -> Result<TcpStream, Box<dyn std::error::Error + Send + Sync>> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    validate_tunnel_dest_host(dest_host)?;
    let mut req = Vec::new();
    req.push(0x04);
    req.push(0x01);
    req.extend_from_slice(&dest_port.to_be_bytes());

    let is_ip = if let Ok(ip) = dest_host.parse::<std::net::Ipv4Addr>() {
        req.extend_from_slice(&ip.octets());
        true
    } else {
        req.extend_from_slice(&[0, 0, 0, 1]);
        false
    };

    if let Some(user) = user {
        req.extend_from_slice(user.as_bytes());
    }
    req.push(0x00);

    if !is_ip {
        req.extend_from_slice(dest_host.as_bytes());
        req.push(0x00);
    }

    stream.write_all(&req).await?;

    let mut resp = [0u8; 8];
    stream.read_exact(&mut resp).await?;
    if resp[1] != 0x5a {
        return Err(
            io::Error::other(format!("SOCKS4 connection rejected: code={}", resp[1])).into(),
        );
    }
    Ok(stream)
}

async fn read_http_connect_headers<S>(
    stream: &mut S,
) -> Result<Vec<u8>, Box<dyn std::error::Error + Send + Sync>>
where
    S: tokio::io::AsyncRead + Unpin,
{
    use tokio::io::AsyncReadExt;
    let mut headers_buf = Vec::new();
    let mut byte_buf = [0u8; 1];
    loop {
        stream.read_exact(&mut byte_buf).await?;
        headers_buf.push(byte_buf[0]);
        if headers_buf.ends_with(b"\r\n\r\n") {
            return Ok(headers_buf);
        }
        if headers_buf.len() > 8192 {
            return Err(io::Error::other("HTTP CONNECT response headers too long").into());
        }
    }
}

fn is_http_connect_status_200(first_line: &str) -> bool {
    let mut parts = first_line.split_ascii_whitespace();
    let Some(proto) = parts.next() else {
        return false;
    };
    let Some(code) = parts.next() else {
        return false;
    };
    (proto.starts_with("HTTP/1.1") || proto.starts_with("HTTP/1.0")) && code == "200"
}

async fn http_connect_tunnel<S>(
    mut stream: S,
    proxy: &ProxyConfig,
    dest_host: &str,
    dest_port: u16,
) -> Result<S, Box<dyn std::error::Error + Send + Sync>>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    use tokio::io::AsyncWriteExt;

    validate_tunnel_dest_host(dest_host)?;
    let auth_header = if let Some((user, Some(pass))) = &proxy.auth {
        use base64::Engine;
        let encoded = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"));
        format!("Proxy-Authorization: Basic {encoded}\r\n")
    } else {
        String::new()
    };
    let target = openproxy_types::proxy_endpoint::authority(dest_host, dest_port);
    let request = format!(
        "CONNECT {target} HTTP/1.1\r\nHost: {target}\r\nProxy-Connection: Keep-Alive\r\n{auth_header}\r\n"
    );
    stream.write_all(request.as_bytes()).await?;

    let headers_buf = read_http_connect_headers(&mut stream).await?;
    let resp_str = String::from_utf8_lossy(&headers_buf);
    let first_line = resp_str.lines().next().unwrap_or("");
    if first_line.split_ascii_whitespace().nth(1) == Some("407") {
        return Err(io::Error::other("Proxy authentication: HTTP CONNECT returned 407").into());
    }
    if !is_http_connect_status_200(first_line) {
        return Err(
            io::Error::other(format!("HTTP CONNECT proxy returned error: {first_line}")).into(),
        );
    }
    Ok(stream)
}

pub(crate) async fn run_proxy_tunnel(
    stream: TcpStream,
    proxy: &ProxyConfig,
    dest_host: &str,
    dest_port: u16,
) -> Result<super::connector_types::MaybeTlsStream, Box<dyn std::error::Error + Send + Sync>> {
    let scheme = proxy.scheme.as_str();
    if scheme == "socks5" {
        let credentials = proxy
            .auth
            .as_ref()
            .and_then(|(u, p)| Some((u.as_str(), p.as_deref()?)));
        socks5_tunnel(stream, dest_host, dest_port, credentials)
            .await
            .and_then(|s| Ok(super::connector_types::Sock::from_tcp(s)?))
            .map(super::connector_types::MaybeTlsStream::Plain)
    } else if scheme == "socks4" {
        socks4_tunnel(
            stream,
            dest_host,
            dest_port,
            proxy.auth.as_ref().map(|(u, _)| u.as_str()),
        )
        .await
        .and_then(|s| Ok(super::connector_types::Sock::from_tcp(s)?))
        .map(super::connector_types::MaybeTlsStream::Plain)
    } else if scheme.eq_ignore_ascii_case("http") {
        http_connect_tunnel(stream, proxy, dest_host, dest_port)
            .await
            .and_then(|s| Ok(super::connector_types::Sock::from_tcp(s)?))
            .map(super::connector_types::MaybeTlsStream::Plain)
    } else if scheme.eq_ignore_ascii_case("https") {
        // Security (OP-28): an `https://` proxy previously degraded to a
        // cleartext TCP CONNECT — the Basic Proxy-Authorization credentials
        // traveled unencrypted to the proxy. Establish TLS to the PROXY first
        // (webpki roots, SNI = proxy host), then run CONNECT inside the TLS
        // session; the destination's own TLS handshake runs on top of the
        // tunnel as usual.
        let server_name = rustls::pki_types::ServerName::try_from(proxy.host.clone())
            .map_err(|e| io::Error::other(format!("bad proxy SNI host: {e}")))?;
        let connector = super::connector_types::tls_connector();
        let tls_stream = connector
            .connect(server_name, stream)
            .await
            .map_err(|e| io::Error::other(format!("TLS handshake to https proxy failed: {e}")))?;
        let tunneled = http_connect_tunnel(tls_stream, proxy, dest_host, dest_port).await?;
        Ok(super::connector_types::MaybeTlsStream::TlsToProxy(
            Box::new(tunneled),
        ))
    } else {
        Err(io::Error::other(format!("Unsupported proxy scheme: {}", proxy.scheme)).into())
    }
}

#[cfg(test)]
mod tests {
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
        let proxy =
            parse_proxy_url(&format!("socks5h://u%3Ax:p%40x@{addr}")).expect("valid proxy URL");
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
}
