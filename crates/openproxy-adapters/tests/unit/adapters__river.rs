use super::*;

#[test]
fn river_config_is_oauth_mixed_and_points_at_services() {
    let adapter = RiverAdapter::new();
    let cfg = adapter.config();
    assert_eq!(cfg.id.as_str(), "river-pilot");
    assert_eq!(cfg.name, "River");
    assert_eq!(cfg.base_url, RIVER_DEFAULT_BASE_URL);
    assert_eq!(cfg.auth_type, AdapterAuthType::OAuth);
    assert_eq!(cfg.format, AdapterFormat::Mixed);

    let meta = adapter.metadata();
    assert!(meta.built_in);
    assert!(!meta.deletable);
    assert!(meta.requires_oauth);
    assert_eq!(meta.oauth_refresh_lead_seconds, Some(300));
}

#[test]
fn river_bearer_header_strips_existing_prefix_and_skips_empty() {
    let adapter = RiverAdapter::new();
    assert_eq!(
        adapter.build_auth_header("at_123"),
        Some(("Authorization".into(), "Bearer at_123".into()))
    );
    assert_eq!(
        adapter.build_auth_header("Bearer at_123"),
        Some(("Authorization".into(), "Bearer at_123".into()))
    );
    assert_eq!(adapter.build_auth_header("   "), None);
}

#[test]
fn river_static_models_cover_the_launch_offer() {
    let models = river_static_models();
    let ids: Vec<&str> = models.iter().map(|m| m.model_id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "moonshotai/Kimi-K3.1-Pro",
            "deepseek-ai/DeepSeek-V4.1-Flash-1214"
        ]
    );
    assert!(
        models
            .iter()
            .all(|m| m.target_format == TargetFormat::Responses)
    );
    assert_eq!(models[0].display_name.as_deref(), Some("Kimi 3.1 Pro"));
}

#[test]
fn river_maps_owning_family_to_wire_format() {
    assert_eq!(
        river_target_format(Some("anthropic")),
        Some(TargetFormat::Anthropic)
    );
    assert_eq!(river_target_format(Some("gemini")), None);
    assert_eq!(river_target_format(Some("google")), None);
    assert_eq!(
        river_target_format(Some("meta")),
        Some(TargetFormat::Responses)
    );
    assert_eq!(river_target_format(None), Some(TargetFormat::Responses));
}

#[test]
fn river_models_url_matches_base() {
    let adapter = RiverAdapter::new();
    assert_eq!(
        adapter.models_url().as_deref(),
        Some("https://services.river.ai/river-pilot/v1/models")
    );
    let custom = RiverAdapter::with_base_url("http://127.0.0.1:9/v1/");
    assert_eq!(
        custom.models_url().as_deref(),
        Some("http://127.0.0.1:9/v1/models")
    );
}

#[test]
fn river_error_code_reads_the_refusal_envelope() {
    assert_eq!(
        parse_river_error_code(r#"{"error":{"code":"sharing_required","retryable":false}}"#)
            .as_deref(),
        Some("sharing_required")
    );
    assert_eq!(
        parse_river_error_code(r#"{"error":{"code":" Terms_Required "}}"#).as_deref(),
        Some("terms_required")
    );
    assert_eq!(parse_river_error_code(r#"{"error":{"code":""}}"#), None);
    assert_eq!(parse_river_error_code(r#"{"error":"nope"}"#), None);
    assert_eq!(parse_river_error_code("not json"), None);
}

fn header_lookup<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

#[test]
fn river_sends_anthropic_version_only_for_anthropic_target() {
    let adapter = RiverAdapter::new();
    let model = ModelId::new("claude-sonnet-4-6");

    let anthropic = adapter.build_headers("Bearer at_123", TargetFormat::Anthropic, &model);
    assert_eq!(
        header_lookup(&anthropic, "anthropic-version"),
        Some(RIVER_ANTHROPIC_VERSION)
    );
    assert_eq!(
        header_lookup(&anthropic, "authorization"),
        Some("Bearer at_123")
    );
    assert_eq!(
        header_lookup(&anthropic, "content-type"),
        Some("application/json")
    );
    let auth_headers = anthropic
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("authorization"))
        .count();
    assert_eq!(auth_headers, 1);

    let responses = adapter.build_headers("at_123", TargetFormat::Responses, &model);
    assert_eq!(header_lookup(&responses, "anthropic-version"), None);
    assert_eq!(
        header_lookup(&responses, "authorization"),
        Some("Bearer at_123")
    );
}

#[test]
fn river_presents_the_river_pilot_client_user_agent() {
    let adapter = RiverAdapter::new();
    let model = ModelId::new("moonshotai/Kimi-K3.1-Pro");
    for target in [TargetFormat::Responses, TargetFormat::Anthropic] {
        let headers = adapter.build_headers("at_123", target, &model);
        let ua = header_lookup(&headers, "user-agent").expect("user-agent");
        assert!(ua.starts_with("river-pilot/"), "{ua}");
        assert_eq!(ua, river_user_agent());
    }
}

#[test]
fn river_chat_url_never_doubles_the_separator() {
    let adapter = RiverAdapter::with_base_url("http://127.0.0.1:9/v1/");
    let model = ModelId::new("m");
    assert_eq!(
        adapter.build_chat_url(TargetFormat::Responses, &model),
        "http://127.0.0.1:9/v1/responses"
    );
    assert_eq!(
        adapter.build_chat_url(TargetFormat::Anthropic, &model),
        "http://127.0.0.1:9/v1/messages"
    );
    assert_eq!(adapter.config().base_url, "http://127.0.0.1:9/v1");

    // Bypass `with_base_url` so the override in `build_chat_url` is what
    // strips the slash; without it the inherited trait path yields `//`.
    let mut raw = RiverAdapter::new();
    raw.config_mut().expect("config_mut").base_url = "http://127.0.0.1:9/v1/".into();
    assert_eq!(
        raw.build_chat_url(TargetFormat::Responses, &model),
        "http://127.0.0.1:9/v1/responses"
    );
    assert_eq!(
        raw.build_chat_url(TargetFormat::Anthropic, &model),
        "http://127.0.0.1:9/v1/messages"
    );
    assert_eq!(
        raw.models_url().as_deref(),
        Some("http://127.0.0.1:9/v1/models")
    );
}

#[tokio::test]
async fn river_fetch_models_does_not_double_the_bearer_prefix() {
    // The auth header is built from the raw stored key; `Bearer at_x` must not
    // become `Bearer Bearer at_x` on the discovery request.
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind");
    let addr = listener.local_addr().expect("addr");
    let handle = tokio::spawn(async move {
        let Ok((mut tcp, _)) = listener.accept().await else {
            return String::new();
        };
        let mut buf = [0u8; 8192];
        let n = tcp.read(&mut buf).await.unwrap_or(0);
        let request = String::from_utf8_lossy(&buf[..n]).into_owned();
        let body = r#"{"data":[{"id":"moonshotai/Kimi-K3.1-Pro","owned_by":"moonshot"}]}"#;
        let resp = format!(
            "HTTP/1.1 200 OK
content-type: application/json
content-length: {}
connection: close

{body}",
            body.len()
        );
        let _ = tcp.write_all(resp.as_bytes()).await;
        let _ = tcp.shutdown().await;
        request
    });

    let mut adapter = RiverAdapter::with_base_url(format!("http://{addr}/v1"));
    adapter.config_mut().expect("config_mut").allow_loopback = true;
    let client = Arc::new(UpstreamClient::new());

    let models = adapter
        .fetch_models(&client, "Bearer at_x")
        .await
        .expect("fetch_models");
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].model_id.as_str(), "moonshotai/Kimi-K3.1-Pro");

    let request = handle.await.expect("join");
    let auth: Vec<&str> = request
        .lines()
        .filter(|line| line.to_ascii_lowercase().starts_with("authorization:"))
        .collect();
    assert_eq!(auth.len(), 1, "{request}");
    let value = auth[0].split_once(':').map(|(_, v)| v.trim());
    assert_eq!(value, Some("Bearer at_x"), "{request}");
    let ua: Vec<&str> = request
        .lines()
        .filter(|line| line.to_ascii_lowercase().starts_with("user-agent:"))
        .collect();
    assert_eq!(ua.len(), 1, "{request}");
    assert_eq!(
        ua[0].split_once(':').map(|(_, v)| v.trim()),
        Some(river_user_agent().as_str()),
        "{request}"
    );
}
