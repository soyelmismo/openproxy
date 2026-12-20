use super::*;

fn req_with_host(host: Option<&str>) -> Request {
    let mut b = Request::builder().uri("/admin");
    if let Some(h) = host {
        b = b.header(header::HOST, h);
    }
    b.body(axum::body::Body::empty()).unwrap()
}

#[test]
fn csp_pins_websocket_origin_to_request_host() {
    let csp = build_csp(sanitized_host(&req_with_host(Some("listo.click"))));
    assert!(csp.contains("ws://listo.click wss://listo.click;"));
    assert!(csp.contains("script-src 'self'"));
    assert!(csp.contains("style-src-elem 'self'"));
    assert!(csp.contains("style-src-attr 'unsafe-inline';"));
    assert!(csp.contains("object-src 'none';"));
    assert!(csp.contains("frame-ancestors 'none';"));
    assert!(!csp.contains(" ws: "), "bare scheme sources must be gone");

    let csp_panel =
        build_csp_with_frame_ancestors_self(sanitized_host(&req_with_host(Some("listo.click"))));
    assert!(csp_panel.contains("frame-ancestors 'self';"));
    assert!(!csp_panel.contains("frame-ancestors 'none';"));
}

#[test]
fn csp_keeps_port_and_ipv6_hosts() {
    assert!(
        build_csp(sanitized_host(&req_with_host(Some("127.0.0.1:8787"))))
            .contains("wss://127.0.0.1:8787;")
    );
    assert!(
        build_csp(sanitized_host(&req_with_host(Some("[::1]:8787")))).contains("ws://[::1]:8787 ")
    );
}

#[test]
fn hostile_host_header_cannot_inject_directives() {
    for bad in [
        "evil.com; script-src 'unsafe-inline'",
        "a b",
        "x'y",
        "",
        "   ",
    ] {
        let csp = build_csp(sanitized_host(&req_with_host(Some(bad))));
        assert!(
            !csp.contains("evil.com"),
            "host {bad:?} must be dropped, got {csp}"
        );
    }
    assert!(build_csp(sanitized_host(&req_with_host(None))).contains("connect-src 'self'"));
}

#[tokio::test]
async fn hsts_only_when_tls_via_trusted_proxy() {
    use axum::body::Body;
    use axum::http::StatusCode;
    use tower::ServiceExt;

    async fn ok_handler() -> &'static str {
        "ok"
    }
    let app = axum::Router::new()
        .route("/x", axum::routing::get(ok_handler))
        .layer(axum::middleware::from_fn(security_headers_test_shim));

    // Plain HTTP (no X-Forwarded-Proto): no HSTS.
    let resp = app
        .clone()
        .oneshot(Request::builder().uri("/x").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(
        resp.headers().get("strict-transport-security").is_none(),
        "no HSTS on plain HTTP"
    );

    // x-forwarded-proto: https from a loopback peer (trusted): HSTS.
    let mut req = Request::builder()
        .uri("/x")
        .header("x-forwarded-proto", "https")
        .body(Body::empty())
        .unwrap();
    req.extensions_mut()
        .insert(axum::extract::ConnectInfo(std::net::SocketAddr::from((
            [127, 0, 0, 1],
            44444,
        ))));
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(
        resp.headers().get("strict-transport-security").unwrap(),
        "max-age=31536000; includeSubDomains"
    );
}

#[test]
fn public_money_surface_gets_the_strict_csp() {
    // Root-fix regression (audit A5-03): the checkout/API surface must
    // not inherit the dashboard's 'unsafe-eval' + alicdn/alibaba policy.
    for path in ["/checkout", "/checkout.js", "/terms", "/v1/credits/order"] {
        assert!(is_public_money_surface(path), "{path}");
    }
    assert!(!is_public_money_surface("/admin/panel"));
    assert!(!is_public_money_surface("/admin"));
    assert!(CSP_PUBLIC_MONEY_SURFACE.contains("script-src 'self';"));
    assert!(!CSP_PUBLIC_MONEY_SURFACE.contains("unsafe-eval"));
    assert!(!CSP_PUBLIC_MONEY_SURFACE.contains("alicdn"));
    assert!(CSP_PUBLIC_MONEY_SURFACE.contains("connect-src 'self';"));
}

/// Test shim standing in for the state-aware middleware: same logic,
/// fixed empty trusted-proxies list (loopback trusted by default).
async fn security_headers_test_shim(req: Request, next: Next) -> Response {
    let served_over_tls = req
        .extensions()
        .get::<axum::extract::ConnectInfo<std::net::SocketAddr>>()
        .map(|ci| ci.0)
        .is_some_and(|peer| crate::client_ip::is_trusted_proxy(peer.ip(), &["127.0.0.1".into()]))
        && req
            .headers()
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.eq_ignore_ascii_case("https"));
    let mut response = next.run(req).await;
    if served_over_tls {
        response.headers_mut().insert(
            header::STRICT_TRANSPORT_SECURITY,
            HeaderValue::from_static("max-age=31536000; includeSubDomains"),
        );
    }
    response
}

#[test]
fn admin_csp_excludes_unsafe_eval_and_third_party_cdns() {
    for csp in [
        build_csp(Some("listo.click")),
        build_csp_with_frame_ancestors_self(Some("listo.click")),
        build_csp(None),
    ] {
        assert!(csp.contains("script-src 'self';"), "{csp}");
        assert!(csp.contains("style-src-elem 'self';"), "{csp}");
        assert!(csp.contains("frame-src 'self';"), "{csp}");
        assert!(
            !csp.contains("unsafe-eval"),
            "admin CSP must not allow unsafe-eval: {csp}"
        );
        assert!(
            !csp.contains("alicdn"),
            "admin CSP must not allow alicdn: {csp}"
        );
        assert!(
            !csp.contains("alibaba"),
            "admin CSP must not allow alibaba: {csp}"
        );
        assert!(
            !csp.contains("aliyuncs"),
            "admin CSP must not allow aliyuncs: {csp}"
        );
    }
}

#[test]
fn zai_captcha_csp_is_strictly_scoped_to_iframe_route() {
    assert!(is_zai_captcha_path("/admin/zai-captcha.html"));
    assert!(!is_zai_captcha_path("/admin"));
    assert!(!is_zai_captcha_path("/admin/callback.html"));
    assert!(!is_zai_captcha_path("/admin/zai-captcha.js"));

    let csp = build_zai_captcha_csp(Some("listo.click"));
    assert!(csp.contains("frame-ancestors 'self';"), "{csp}");
    assert!(csp.contains("https://o.alicdn.com"), "{csp}");
    assert!(
        csp.contains("http://listo.click https://listo.click"),
        "{csp}"
    );
    assert!(csp.contains("default-src 'none';"), "{csp}");
}
