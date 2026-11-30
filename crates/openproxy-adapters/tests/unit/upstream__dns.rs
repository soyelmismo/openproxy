use super::*;

#[tokio::test]
async fn resolve_public_host_rejects_private_literals_even_in_test_builds() {
    // `cfg!(test)` relaxes `resolve_host`'s own SSRF gate; the public
    // variant must still refuse private/reserved targets.
    for bad in [
        "127.0.0.1",
        "10.1.2.3",
        "192.168.0.1",
        "169.254.169.254",
        "0.0.0.0",
        "::1",
        "fd00::1",
    ] {
        let err = resolve_public_host(bad, 80).await.expect_err(bad);
        assert!(
            err.to_string().contains("private or reserved"),
            "{bad}: {err}"
        );
    }
}

#[tokio::test]
async fn resolve_public_host_accepts_public_literals() {
    let addrs = resolve_public_host("1.1.1.1", 443)
        .await
        .expect("public ip");
    assert_eq!(addrs, vec!["1.1.1.1:443".parse::<SocketAddr>().unwrap()]);
}

#[tokio::test]
async fn resolve_public_host_blocks_ipv6_ssrf_variants_and_allows_public_ipv6() {
    for bad in [
        "64:ff9b::127.0.0.1",
        "64:ff9b:1::10.0.0.1",
        "::ffff:169.254.169.254",
        "2002:7f00:0001::1",
        "2001:0000::1",
        "fec0::1",
    ] {
        let err = resolve_public_host(bad, 443).await.expect_err(bad);
        assert!(
            err.to_string().contains("private or reserved"),
            "expected SSRF rejection for {bad}, got: {err}"
        );
    }

    let public_v6 = "2606:4700:4700::1111";
    let addrs = resolve_public_host(public_v6, 443)
        .await
        .expect("public IPv6 literal should be allowed");
    assert_eq!(
        addrs,
        vec!["[2606:4700:4700::1111]:443".parse::<SocketAddr>().unwrap()]
    );
}
