use super::*;
use crate::spoofer::opencode::{
    DEFAULT_OPENCODE_VERSION, OPENCODE_ID_SUFFIX_LEN, OPENCODE_ID_TOTAL_LEN, OPENCODE_PROJECT_HASH,
    OPENCODE_SPOOFING_HEADERS, OPENCODE_TEST_LOCK, OpenCodeSpoofer, current_opencode_ua,
    current_opencode_version, has_valid_opencode_version, is_valid_opencode_request_id,
    decode_canonical_timestamp, is_fresh_opencode_session_id, is_valid_opencode_session_id,
    opencode_latest_version_url, reset_dynamic_opencode_overrides,
    set_dynamic_opencode_extra_header, set_dynamic_opencode_version, stable_opencode_session_id,
    translate_session_id,
};
use crate::upstream::UpstreamRequest;
use http::HeaderValue;

pub(super) fn assert_opencode_id(prefix: &str, id: &str) {
    assert!(id.starts_with(prefix), "expected prefix {prefix}, got {id}");
    assert_eq!(
        id.len(),
        OPENCODE_ID_TOTAL_LEN,
        "total id length mismatch: {id}"
    );
    let suffix = &id[prefix.len()..];
    assert_eq!(
        suffix.len(),
        OPENCODE_ID_SUFFIX_LEN,
        "id suffix length mismatch"
    );
    let (hex_part, b62_part) = suffix.split_at(12);
    assert!(
        hex_part
            .chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)),
        "first 12 chars of suffix must be lowercase hex: {id}"
    );
    assert!(
        b62_part.chars().all(|c| c.is_ascii_alphanumeric()),
        "trailing 14 chars must be base62 alphanumeric: {id}"
    );
    // Check that adversarial 30-byte UTF-8 inputs with multibyte characters at index 12 do not panic
    let adversarial_session = format!("ses_{}é{}", "a".repeat(11), "a".repeat(13));
    assert_eq!(adversarial_session.len(), 30);
    assert!(!is_valid_opencode_session_id(&adversarial_session));

    let adversarial_request = format!("msg_{}é{}", "a".repeat(11), "a".repeat(13));
    assert_eq!(adversarial_request.len(), 30);
    assert!(!is_valid_opencode_request_id(&adversarial_request));

    let translated = translate_session_id(&adversarial_session, None);
    assert!(is_valid_opencode_session_id(&translated));
    assert_ne!(translated, adversarial_session);

    if prefix == "ses_" {
        assert!(is_valid_opencode_session_id(id), "invalid session id: {id}");
    } else if prefix == "msg_" {
        assert!(is_valid_opencode_request_id(id), "invalid request id: {id}");
    }
}

#[test]
fn test_opencode_spoofer() {
    let _guard = OPENCODE_TEST_LOCK.lock().unwrap();
    reset_dynamic_opencode_overrides();
    let spoofer = OpenCodeSpoofer;
    let headers = spoofer.headers();

    // Static headers preserved as-is.
    for &(k, v) in OPENCODE_SPOOFING_HEADERS {
        if k == "User-Agent" {
            let cur_ua = current_opencode_ua();
            assert!(
                headers
                    .iter()
                    .any(|(name, val)| name == k && val == &cur_ua),
                "missing dynamic header {k}={cur_ua}"
            );
        } else {
            assert!(
                headers.iter().any(|(name, val)| name == k && val == v),
                "missing static header {k}={v}"
            );
        }
    }

    // Dynamic session ID follows ses_ + 12 hex + 14 Base62 chars.
    let session_id = headers
        .iter()
        .find(|(k, _)| k == "x-opencode-session")
        .map(|(_, v)| v.as_str())
        .expect("missing x-opencode-session");
    assert_opencode_id("ses_", session_id);

    // x-opencode-request must NOT be present (not sent by real CLI)
    assert!(
        !headers.iter().any(|(k, _)| k == "x-opencode-request"),
        "x-opencode-request should not be sent"
    );

    // Session aliases must all carry the same value as x-opencode-session
    for alias in [
        "x-opencode-session-id",
        "x-session-affinity",
        "x-session-id",
    ] {
        let alias_val = headers
            .iter()
            .find(|(k, _)| k == alias)
            .map_or_else(|| panic!("missing {alias}"), |(_, v)| v.as_str());
        assert_eq!(
            alias_val, session_id,
            "{alias} must match x-opencode-session"
        );
    }

    // b3 / traceparent ARE part of the native CLI set: the compiled binary's
    // OTEL layer injects them (captured on the wire 2026-11-22). The trace id
    // is stable per process; span id and parent span id are fresh per request.
    let b3 = headers
        .iter()
        .find(|(k, _)| k == "b3")
        .map_or_else(|| panic!("b3 missing"), |(_, v)| v.as_str());
    let b3_parts: Vec<&str> = b3.split('-').collect();
    assert_eq!(
        b3_parts.len(),
        4,
        "b3 must be multi-hop: trace-span-1-parent"
    );
    assert_eq!(b3_parts[2], "1", "b3 sampled flag");
    assert_eq!(b3_parts[0].len(), 32, "b3 trace id is 32 hex");
    assert_eq!(b3_parts[1].len(), 16, "b3 span id is 16 hex");
    assert_eq!(b3_parts[3].len(), 16, "b3 parent span is 16 hex");
    let tp = headers
        .iter()
        .find(|(k, _)| k == "traceparent")
        .map_or_else(|| panic!("traceparent missing"), |(_, v)| v.as_str());
    let tp_parts: Vec<&str> = tp.split('-').collect();
    assert_eq!(tp_parts.len(), 4, "traceparent 00-trace-span-01");
    assert_eq!(tp_parts[0], "00", "traceparent version");
    assert_eq!(
        tp_parts[1], b3_parts[0],
        "traceparent and b3 share the trace id"
    );
    assert_eq!(
        tp_parts[2], b3_parts[1],
        "traceparent and b3 share the span id"
    );
    assert_eq!(tp_parts[3], "01", "traceparent sampled flag");

    // Client flag is fixed to "cli".
    assert!(
        headers
            .iter()
            .any(|(k, v)| k == "x-opencode-client" && v == "cli")
    );

    // The session id is stable across calls: the CLI keeps one identity per
    // conversation and derives every alias from it.
    let second_headers = spoofer.headers();
    let second_session = second_headers
        .iter()
        .find(|(k, _)| k == "x-opencode-session")
        .map(|(_, v)| v.as_str())
        .expect("missing x-opencode-session");
    assert_eq!(session_id, second_session);
}

#[test]
fn test_opencode_spoofer_apply_to_request() {
    let _guard = OPENCODE_TEST_LOCK.lock().unwrap();
    reset_dynamic_opencode_overrides();
    let spoofer = OpenCodeSpoofer;
    let mut req = UpstreamRequest::get("https://dummy.url");
    spoofer.apply_to_request(&mut req);

    let session_id = req
        .headers
        .get("x-opencode-session")
        .expect("missing dynamic x-opencode-session");
    assert_opencode_id("ses_", session_id.to_str().expect("session id not ascii"));

    // x-opencode-request must NOT be present
    assert!(req.headers.get("x-opencode-request").is_none());

    // Session aliases present with same value
    let session_val = session_id.to_str().unwrap();
    for alias in [
        "x-opencode-session-id",
        "x-session-affinity",
        "x-session-id",
    ] {
        assert_eq!(
            req.headers.get(alias).map(|v| v.to_str().unwrap_or("")),
            Some(session_val),
            "missing or wrong {alias}"
        );
    }

    // b3 / traceparent are part of the native CLI set (OTEL layer of the
    // compiled binary); shapes verified in the headers() test above.
    assert!(req.headers.get("b3").is_some(), "b3 must be sent");
    assert!(
        req.headers.get("traceparent").is_some(),
        "traceparent must be sent"
    );

    assert_eq!(
        req.headers.get("x-opencode-client").unwrap(),
        HeaderValue::from_str("cli").unwrap()
    );
    assert_eq!(
        req.headers.get("x-opencode-project").unwrap(),
        HeaderValue::from_str(OPENCODE_PROJECT_HASH).unwrap()
    );
    assert_eq!(
        req.headers.get("User-Agent").unwrap(),
        current_opencode_ua().as_str()
    );
    assert!(req.headers.get("opencode-version").is_none());
    assert!(req.headers.get("openai-beta").is_none());
}

#[test]
fn test_opencode_translate_session_id() {
    // A well-formed id whose embedded timestamp is still inside the window is
    // preserved as-is.
    let valid = generate_session_id();
    assert!(is_fresh_opencode_session_id(&valid));
    assert_eq!(translate_session_id(&valid, None), valid);
    assert_eq!(translate_session_id(&format!("  {valid}  "), None), valid);

    // Well-formed but stale (capture 2026-12-26: gateway answers 429): the
    // prefix is re-stamped with now, the 14-char tail keeps the identity.
    let stale = "ses_f534dfae8ffeCy4Ee4tLWNygDc";
    assert!(is_valid_opencode_session_id(stale));
    assert!(!is_fresh_opencode_session_id(stale));
    let restamped = translate_session_id(stale, None);
    assert_ne!(restamped, stale);
    assert!(is_fresh_opencode_session_id(&restamped));
    assert_eq!(&restamped[16..], &stale[16..]);
    assert_eq!(translate_session_id(stale, None), restamped);

    // Translates foreign / UUID identities deterministically into valid IDs.
    let raw_uuid = "claude:550e8400-e29b-41d4-a716-446655440000";
    let translated1 = translate_session_id(raw_uuid, Some("claude"));
    let translated2 = translate_session_id(raw_uuid, Some("claude"));
    assert_eq!(translated1, translated2);
    assert_opencode_id("ses_", &translated1);
    assert!(is_fresh_opencode_session_id(&translated1));

    // Different tools or session inputs produce distinct sessions.
    let different_tool = translate_session_id(raw_uuid, Some("cursor"));
    assert_ne!(translated1, different_tool);
    assert_opencode_id("ses_", &different_tool);
}

#[test]
fn test_opencode_canonical_timestamp_window() {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64;
    let stamp = |ts: u64, counter: u64| {
        let value = !(((ts as u128) * 0x1000) + counter as u128);
        format!(
            "ses_{:012x}AbCdEfGhIjKlMn",
            (value as u64) & ((1u64 << 48) - 1)
        )
    };

    // Window bisected against the live gateway: ~89 days past, ~26 h future.
    assert!(is_fresh_opencode_session_id(&stamp(now, 1)));
    assert!(is_fresh_opencode_session_id(&stamp(now - 80 * 86_400_000, 1)));
    assert!(!is_fresh_opencode_session_id(&stamp(now - 95 * 86_400_000, 1)));
    assert!(is_fresh_opencode_session_id(&stamp(now + 20 * 3_600_000, 1)));
    assert!(!is_fresh_opencode_session_id(&stamp(now + 30 * 3_600_000, 1)));

    // Counter 0 is rejected upstream even with a fresh timestamp.
    assert!(!is_fresh_opencode_session_id(&stamp(now, 0)));
    assert_eq!(decode_canonical_timestamp(&stamp(now, 1)), Some(now));
}

#[test]
fn test_opencode_version_validation() {
    assert!(has_valid_opencode_version("opencode/1.18.31"));
    assert!(has_valid_opencode_version("opencode/1.17.0"));
    assert!(has_valid_opencode_version("opencode/1.19.0"));
    assert!(has_valid_opencode_version("opencode/2.0.0"));
    assert!(has_valid_opencode_version(
        "opencode/1.18.31 ai-sdk/provider-utils/4.0.40 runtime/bun/1.3.14"
    ));

    // The four-segment shape the spoofer itself generates must validate too,
    // otherwise the "preserve downstream UA" flag can never be true for us.
    assert!(has_valid_opencode_version("opencode/latest/2.3.2/cli"));
    assert!(has_valid_opencode_version("opencode/latest/1.19.6/cli"));
    assert!(has_valid_opencode_version("opencode/beta/2.1.0/cli"));
    assert!(has_valid_opencode_version("opencode/local/2.0.0-dev/cli"));

    // Outdated (< 1.17) or non-OpenCode versions return false.
    assert!(!has_valid_opencode_version("opencode/1.16.9"));
    assert!(!has_valid_opencode_version("opencode/1.15.0"));
    assert!(!has_valid_opencode_version("opencode"));
    assert!(!has_valid_opencode_version("opencode/"));
    assert!(!has_valid_opencode_version("Claude-Code/1.0"));
    assert!(!has_valid_opencode_version("curl/7.68.0"));
}

#[test]
fn test_opencode_session_id_is_stable_across_process() {
    let _guard = OPENCODE_TEST_LOCK.lock().unwrap();
    // Every call resolves the same identity: the CLI keeps one session per
    // conversation, and a fresh id per request costs sticky routing and cache.
    let first = stable_opencode_session_id();
    assert_opencode_id("ses_", &first);
    assert_eq!(first, stable_opencode_session_id());

    let headers = OpenCodeSpoofer.headers();
    let from_headers = headers
        .iter()
        .find(|(k, _)| k == "x-opencode-session")
        .map(|(_, v)| v.as_str())
        .unwrap();
    assert_eq!(from_headers, first);

    // Every alias carries the same value, as the CLI derives them from one affinity.
    for alias in [
        "x-opencode-session-id",
        "x-session-affinity",
        "x-session-id",
    ] {
        assert_eq!(
            headers
                .iter()
                .find(|(k, _)| k == alias)
                .map(|(_, v)| v.as_str()),
            Some(first.as_str()),
            "{alias} must match the stable session id"
        );
    }
}

#[test]
fn test_opencode_apply_to_header_map_upgrades_and_preserves() {
    let _guard = OPENCODE_TEST_LOCK.lock().unwrap();
    reset_dynamic_opencode_overrides();
    let spoofer = OpenCodeSpoofer;

    // Upgrades foreign User-Agent and translates foreign session.
    let mut req1 = UpstreamRequest::get("https://dummy.url");
    req1.headers.insert(
        http::header::USER_AGENT,
        HeaderValue::from_static("Claude-Code/1.0"),
    );
    req1.headers.insert(
        http::header::HeaderName::from_static("x-opencode-session"),
        HeaderValue::from_static("uuid-1234-5678"),
    );
    spoofer.apply_to_request(&mut req1);

    assert_eq!(
        req1.headers.get(http::header::USER_AGENT).unwrap(),
        current_opencode_ua().as_str()
    );
    let session1 = req1
        .headers
        .get("x-opencode-session")
        .unwrap()
        .to_str()
        .unwrap();
    assert_opencode_id("ses_", session1);
    assert_ne!(session1, "uuid-1234-5678");

    // Preserves authentic downstream OpenCode User-Agent and valid session.
    let mut req2 = UpstreamRequest::get("https://dummy.url");
    req2.headers.insert(
        http::header::USER_AGENT,
        HeaderValue::from_static("opencode/1.19.0 custom-flag"),
    );
    let valid_session = "ses_f534dfae8ffeCy4Ee4tLWNygDc";
    req2.headers.insert(
        http::header::HeaderName::from_static("x-opencode-session"),
        HeaderValue::from_static(valid_session),
    );
    spoofer.apply_to_request(&mut req2);

    assert_eq!(
        req2.headers.get(http::header::USER_AGENT).unwrap(),
        HeaderValue::from_static("opencode/1.19.0 custom-flag")
    );
    assert_eq!(
        req2.headers.get("x-opencode-session").unwrap(),
        HeaderValue::from_static(valid_session)
    );

    // Translates candidate x-session-id when x-opencode-session is absent.
    let mut req3 = UpstreamRequest::get("https://dummy.url");
    req3.headers.insert(
        http::header::HeaderName::from_static("x-session-id"),
        HeaderValue::from_static("foreign-session-abc"),
    );
    spoofer.apply_to_request(&mut req3);
    let session3 = req3
        .headers
        .get("x-opencode-session")
        .unwrap()
        .to_str()
        .unwrap();
    assert_opencode_id("ses_", session3);
    assert_eq!(session3, translate_session_id("foreign-session-abc", None));
}

#[test]
fn test_opencode_dynamic_version_and_extra_headers() {
    let _guard = OPENCODE_TEST_LOCK.lock().unwrap();
    reset_dynamic_opencode_overrides();

    assert_eq!(current_opencode_version(), "2.3.2");
    assert_eq!(current_opencode_ua(), "opencode/latest/2.3.2/cli");

    set_dynamic_opencode_version("1.25.4");
    assert_eq!(current_opencode_version(), "1.25.4");
    assert_eq!(current_opencode_ua(), "opencode/latest/1.25.4/cli");

    set_dynamic_opencode_extra_header("x-opencode-canary", "alpha-3");
    let headers = OpenCodeSpoofer.headers();
    assert!(
        headers
            .iter()
            .any(|(k, v)| k == "User-Agent" && v == "opencode/latest/1.25.4/cli")
    );
    assert!(
        headers
            .iter()
            .any(|(k, v)| k == "x-opencode-canary" && v == "alpha-3")
    );

    let mut req = UpstreamRequest::get("https://dummy.url");
    OpenCodeSpoofer.apply_to_request(&mut req);
    assert_eq!(
        req.headers.get("User-Agent").unwrap(),
        HeaderValue::from_static("opencode/latest/1.25.4/cli")
    );
    assert_eq!(
        req.headers.get("x-opencode-canary").unwrap(),
        HeaderValue::from_static("alpha-3")
    );

    reset_dynamic_opencode_overrides();
    assert_eq!(current_opencode_version(), "2.3.2");
}

#[test]
fn test_opencode_version_refresh_reads_the_published_line() {
    // The refresh must poll the package that publishes the major the UA
    // announces. `opencode-ai` is the frozen 1.x line; polling it degrades the
    // UA on the first discovery without failing anywhere.
    assert_eq!(
        opencode_latest_version_url(),
        "https://registry.npmjs.org/@opencode/cli/latest"
    );
    assert!(
        opencode_latest_version_url().contains("@opencode%2fcli")
            || opencode_latest_version_url().contains("@opencode/cli"),
        "refresh URL must target the 2.x package"
    );
    assert_eq!(DEFAULT_OPENCODE_VERSION, "2.3.2");
}
