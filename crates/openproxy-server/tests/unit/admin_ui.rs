use super::*;

#[tokio::test]
async fn denies_source_tests_maps_and_unknown_assets() {
    for path in [
        "src/main.ts",
        "src/i18n/en.json",
        "tests/test.js",
        "dist/app.js.map",
        "styles/index.css.map",
        "../index.html",
        "package.json",
        "missing",
    ] {
        assert!(DashboardAssets::get(path).is_none(), "embedded {path}");
        let response = serve_asset(
            format!("/admin/{path}").parse().unwrap(),
            Default::default(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path}");
    }
}

#[cfg(feature = "payments")]
#[tokio::test]
async fn money_pages_use_external_styles_compatible_with_strict_csp() {
    let checkout = include_str!("../../web/src/static/checkout.html");
    for html in [checkout, TERMS_SHELL_HEAD, TERMS_BODY] {
        assert!(
            !html.contains("<style>"),
            "inline CSS is blocked by money CSP"
        );
        assert!(
            !html.contains("<script>"),
            "inline JS is blocked by money CSP"
        );
    }
    for (html, path) in [
        (checkout, "styles/checkout.css"),
        (TERMS_SHELL_HEAD, "styles/terms.css"),
    ] {
        assert!(html.contains(&format!("href=\"/admin/{path}\"")));
        let response = serve_asset(
            format!("/admin/{path}").parse().unwrap(),
            Default::default(),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(
            response.headers()[header::CONTENT_TYPE]
                .to_str()
                .unwrap()
                .starts_with("text/css")
        );
    }
}

#[test]
fn preserves_styles_fonts_and_bundles() {
    for path in DashboardAssets::iter() {
        assert!(is_public_asset(&path), "unexpected embedded asset: {path}");
    }
    assert!(DashboardAssets::get("styles/index.css").is_some());
    assert!(DashboardAssets::get("fonts/Ubuntu-Regular.ttf").is_some());
    assert!(I18nAssets::get("en.json").is_some());
}
