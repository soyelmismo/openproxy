use super::*;

#[test]
fn chat_resolves_with_ttft_and_chunk_overrides() {
    let t = TimeoutProfile::Chat.resolve();
    assert_eq!(t.headers_ms, 6_000);
    assert_eq!(t.body_chunk_ms, 90_000);
    assert_eq!(t.total_ms, 300_000);
    assert_eq!(t.dns_ms, 5_000);
}

#[test]
fn oauth_is_aggressive() {
    let t = TimeoutProfile::OAuth.resolve();
    assert!(t.total_ms <= 10_000);
    assert!(t.headers_ms <= 5_000);
}

#[test]
fn custom_passes_through() {
    let custom = ResolvedTimeouts {
        dns_ms: 1,
        dial_ms: 2,
        tls_ms: 3,
        write_ms: 4,
        headers_ms: 5,
        body_chunk_ms: 6,
        total_ms: 7,
    };
    let resolved = TimeoutProfile::Custom(custom).resolve();
    assert_eq!(resolved, custom);
}
