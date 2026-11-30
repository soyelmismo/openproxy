use super::*;
use http::HeaderValue;

#[test]
fn test_apply_cline_spoofing_headers() {
    use crate::spoofer::{
        CLINE_TEST_LOCK, current_cline_ua, current_cline_version, reset_dynamic_cline_overrides,
    };

    let _guard = CLINE_TEST_LOCK.lock().unwrap();
    reset_dynamic_cline_overrides();

    let mut req = UpstreamRequest::post_json("http://dummy.com", bytes::Bytes::new());
    apply_cline_spoofing_headers(&mut req);

    for &(k, v) in CLINE_SPOOFING_HEADERS {
        let header_value = req.headers.get(k).expect("header missing");
        if k == "user-agent" {
            assert_eq!(header_value, current_cline_ua().as_str());
        } else if k == "x-client-version" || k == "x-core-version" {
            assert_eq!(header_value, current_cline_version().as_str());
        } else {
            assert_eq!(header_value, HeaderValue::from_str(v).unwrap());
        }
    }
}

#[test]
fn test_wrap_request_body_modifies_model_and_stream() {
    let adapter = ClineAdapter::new();
    let json_body = serde_json::json!({
        "model": "somemodel:free",
        "messages": [],
        "stream": false
    });
    let body_bytes = bytes::Bytes::from(serde_json::to_vec(&json_body).unwrap());

    let resolved_target = openproxy_types::context::ResolvedTarget {
        target: openproxy_types::combos::ComboTarget {
            id: openproxy_types::ComboTargetId(1),
            combo_id: openproxy_types::ComboId(1),
            provider_id: openproxy_types::ProviderId::new("cline"),
            account_id: None,
            model_row_id: Some(openproxy_types::ModelRowId(1)),
            sub_combo_id: None,
            priority_order: 0,
            weight: 100,
            active: true,
            rate_limit_scope: openproxy_types::providers::RateLimitScope::Account,
            cooldown_mode: None,
            cooldown_base_secs: None,
            cooldown_max_secs: None,
            cooldown_factor: None,
            thinking_effort: None,
            description: None,
            selected_accounts: None,
            client_profile: None,
            reserve: false,
            inherited_target_id: None,
        },
        model: openproxy_types::Model {
            row_id: openproxy_types::ModelRowId(1),
            provider_id: openproxy_types::ProviderId::new("cline"),
            target_format: openproxy_types::TargetFormat::Openai,
            discovered_at: openproxy_types::now_unix_secs_str().into_boxed_str(),
            expires_at: None,
            model_id: openproxy_types::ModelId::new("somemodel"),
            display_name: None,
            context_length: None,
            max_output_tokens: None,
            model_type: "chat".into(),
            family: None,
            input_modalities_json: None,
            output_modalities_json: None,
            capabilities_json: None,
            timeout_overrides_json: None,
            active: true,
            last_test_status: None,
            last_test_at: None,
            custom: false,
            ..Default::default()
        },
        api_key: "dummy".to_string(),
        api_key_label: None,
        custom_meta: None,
    };

    let result = adapter
        .wrap_request_body(
            body_bytes,
            openproxy_types::TargetFormat::Openai,
            &openproxy_types::ModelId::new("somemodel:free"),
            &resolved_target,
        )
        .expect("should wrap body successfully");

    let wrapped_json: serde_json::Value = serde_json::from_slice(&result).unwrap();
    assert_eq!(
        wrapped_json.get("model").unwrap().as_str().unwrap(),
        "somemodel"
    );
    assert!(wrapped_json.get("stream").unwrap().as_bool().unwrap());
}

#[test]
fn test_make_cline_model_id() {
    assert_eq!(make_cline_model_id("gpt-4o".to_string(), false), "gpt-4o");
    assert_eq!(
        make_cline_model_id("gpt-4o".to_string(), true),
        "gpt-4o:free"
    );
    assert_eq!(
        make_cline_model_id("gpt-4o:free".to_string(), true),
        "gpt-4o:free"
    );
    assert_eq!(
        make_cline_model_id("gpt-4o-free".to_string(), true),
        "gpt-4o-free"
    );
}

#[test]
fn test_build_auth_header() {
    let adapter = ClineAdapter::new();
    let header1 = adapter
        .build_auth_header("token123")
        .expect("header missing");
    assert_eq!(
        header1,
        (
            "Authorization".to_string(),
            "Bearer workos:token123".to_string()
        )
    );

    let header2 = adapter
        .build_auth_header("workos:token123")
        .expect("header missing");
    assert_eq!(
        header2,
        (
            "Authorization".to_string(),
            "Bearer workos:token123".to_string()
        )
    );
}

#[test]
fn test_cline_build_headers_with_extra_and_dynamic_overrides() {
    use crate::spoofer::{
        CLINE_TEST_LOCK, reset_dynamic_cline_overrides, set_dynamic_cline_extra_header,
        set_dynamic_cline_version,
    };

    let _guard = CLINE_TEST_LOCK.lock().unwrap();
    reset_dynamic_cline_overrides();

    let mut adapter = ClineAdapter::new();
    let cfg = adapter.config_mut().expect("config_mut");
    cfg.extra_headers
        .push(("x-admin-rule".into(), "active".into()));

    set_dynamic_cline_version("4.9.1");
    set_dynamic_cline_extra_header("x-cline-custom-tag", "tag-val");

    let headers =
        adapter.build_headers("my-token", TargetFormat::Openai, &ModelId::new("somemodel"));
    let find = |k: &str| {
        headers
            .iter()
            .find(|(hk, _)| hk.eq_ignore_ascii_case(k))
            .map(|(_, v)| v.as_str())
    };

    assert_eq!(find("authorization"), Some("Bearer workos:my-token"));
    assert_eq!(find("content-type"), Some("application/json"));
    assert_eq!(find("user-agent"), Some("Cline/4.9.1"));
    assert_eq!(find("x-client-version"), Some("4.9.1"));
    assert_eq!(find("x-core-version"), Some("4.9.1"));
    assert_eq!(find("x-admin-rule"), Some("active"));
    assert_eq!(find("x-cline-custom-tag"), Some("tag-val"));

    reset_dynamic_cline_overrides();
}

#[test]
fn test_cline_default_headers_contract() {
    use crate::spoofer::{
        CLINE_TEST_LOCK, current_cline_ua, current_cline_version, reset_dynamic_cline_overrides,
    };

    let _guard = CLINE_TEST_LOCK.lock().unwrap();
    reset_dynamic_cline_overrides();

    let adapter = ClineAdapter::new();
    let headers = adapter.build_headers(
        "access-token-123",
        TargetFormat::Openai,
        &ModelId::new("somemodel"),
    );
    let find = |k: &str| {
        headers
            .iter()
            .find(|(hk, _)| hk.eq_ignore_ascii_case(k))
            .map(|(_, v)| v.as_str())
    };

    // Strict bijective closed-world set equality contract
    let actual_keys: std::collections::BTreeSet<String> = headers
        .iter()
        .map(|(k, _)| k.to_ascii_lowercase())
        .collect();
    let expected_keys: std::collections::BTreeSet<String> = [
        "authorization",
        "content-type",
        "http-referer",
        "x-title",
        "user-agent",
        "x-is-multiroot",
        "x-client-type",
        "x-client-version",
        "x-platform",
        "x-platform-version",
        "x-core-version",
    ]
    .into_iter()
    .map(String::from)
    .collect();

    assert_eq!(
        actual_keys, expected_keys,
        "Cline contract breach: header added or removed"
    );

    assert_eq!(
        find("authorization"),
        Some("Bearer workos:access-token-123")
    );
    assert_eq!(find("content-type"), Some("application/json"));
    assert_eq!(find("http-referer"), Some("https://cline.bot"));
    assert_eq!(find("x-title"), Some("Cline"));
    assert_eq!(find("user-agent"), Some(current_cline_ua().as_str()));
    assert_eq!(find("x-is-multiroot"), Some("false"));
    assert_eq!(find("x-client-type"), Some("VSCode Extension"));
    assert_eq!(
        find("x-client-version"),
        Some(current_cline_version().as_str())
    );
    assert_eq!(find("x-platform"), Some("Visual Studio Code"));
    assert_eq!(find("x-platform-version"), Some("1.96.0"));
    assert_eq!(
        find("x-core-version"),
        Some(current_cline_version().as_str())
    );
}

#[test]
fn test_map_cline_entry() {
    let entry_paid = ClineModelEntry {
        id: "claude-3-5-sonnet".to_string(),
        name: "Claude 3.5 Sonnet".to_string(),
    };
    let discovered_paid = map_cline_entry(entry_paid, false);
    assert_eq!(discovered_paid.model_id.as_str(), "claude-3-5-sonnet");
    assert_eq!(
        discovered_paid.display_name.as_deref(),
        Some("Claude 3.5 Sonnet")
    );
    assert_eq!(discovered_paid.target_format, TargetFormat::Openai);
    assert_eq!(discovered_paid.context_length, Some(128_000));
    assert_eq!(discovered_paid.max_output_tokens, Some(8_192));
    let caps = discovered_paid
        .capabilities
        .expect("capabilities should be set");
    assert_eq!(caps.vision, Some(true));
    assert_eq!(caps.tool_calling, Some(true));
    assert_eq!(caps.reasoning, Some(true));
    assert_eq!(caps.thinking, Some(true));

    let entry_free = ClineModelEntry {
        id: "gpt-4o".to_string(),
        name: "GPT-4o Free".to_string(),
    };
    let discovered_free = map_cline_entry(entry_free, true);
    assert_eq!(discovered_free.model_id.as_str(), "gpt-4o:free");
    assert_eq!(discovered_free.display_name.as_deref(), Some("GPT-4o Free"));
}
