use super::*;

#[test]
fn test_xxhash64_vectors() {
    assert_eq!(xxhash64(b"", 0), 0xef46db3751d8e999);
    assert_eq!(xxhash64(b"", CLAUDE_CCH_SEED), 0xb8b30e7de65b46c5);
    assert_eq!(xxhash64(b"a", 0), 0xd24ec4f1a98c6e5b);
    assert_eq!(xxhash64(b"a", CLAUDE_CCH_SEED), 0xde28ae28b0e07bb2);
    assert_eq!(xxhash64(b"abc", 0), 0x44bc2cf5ad770999);
    assert_eq!(xxhash64(b"abc", CLAUDE_CCH_SEED), 0xdfc4f4d6913699b6);
    assert_eq!(
        xxhash64(b"12345678901234567890123456789012", 0),
        0x40fd1aa52d98274c
    );
    assert_eq!(
        xxhash64(b"12345678901234567890123456789012", CLAUDE_CCH_SEED),
        0xa3bce22fc71acdc4
    );
    assert_eq!(xxhash64(b"hello world", 0), 0x45ab6734b21e6968);
    assert_eq!(
        xxhash64(b"hello world", CLAUDE_CCH_SEED),
        0x6626964767a58cef
    );
}

#[test]
fn test_sign_anthropic_messages_body_known_vectors() {
    let base = r#"{"model":"model-a","messages":[{"role":"user","content":[{"type":"text","text":"x"}]}],"system":[{"type":"text","text":"x-anthropic-billing-header: cc_version=2.1.220.test; cc_entrypoint=sdk-cli; cch=00000;"},{"type":"text","text":"system-x"}],"tools":[],"metadata":{"user_id":"meta-x"},"max_tokens":1,"thinking":{"type":"adaptive","display":"omitted"},"context_management":{"edits":[{"type":"clear_thinking_20251015","keep":"all"}]},"output_config":{"effort":"high"},"stream":true}"#;

    let tests = [
        ("base", base.to_string(), "7ee87"),
        ("model value ignored", base.replace(r#""model":"model-a""#, r#""model":"model-b""#), "7ee87"),
        ("max tokens ignored", base.replace(r#""max_tokens":1"#, r#""max_tokens":2"#), "7ee87"),
        ("message changes hash", base.replace(r#""text":"x""#, r#""text":"y""#), "b9cc8"),
        ("system changes hash", base.replace(r#""system-x""#, r#""system-y""#), "a30d3"),
        ("metadata changes hash", base.replace(r#""user_id":"meta-x""#, r#""user_id":"meta-y""#), "7a89d"),
        ("thinking changes hash", base.replace(r#""thinking":{"type":"adaptive","display":"omitted"}"#, r#""thinking":{"type":"disabled"}"#), "7205c"),
        ("context changes hash", base.replace(r#""context_management":{"edits":[{"type":"clear_thinking_20251015","keep":"all"}]}"#, r#""context_management":{"edits":[]}"#), "05073"),
        ("effort changes hash", base.replace(r#""effort":"high""#, r#""effort":"low""#), "12366"),
        ("stream changes hash", base.replace(r#""stream":true"#, r#""stream":false"#), "60400"),
        ("tool changes hash", base.replace(r#""tools":[]"#, r#""tools":[{"name":"t","description":"d","input_schema":{"type":"object"}}]"#), "3d78d"),
        ("extra field changes hash", base.replace(r#""stream":true}"#, r#""stream":true,"extra_top":"extra"}"#), "2d622"),
        ("field order remains significant", r#"{"stream":true,"output_config":{"effort":"high"},"context_management":{"edits":[{"type":"clear_thinking_20251015","keep":"all"}]},"thinking":{"type":"adaptive","display":"omitted"},"max_tokens":1,"metadata":{"user_id":"meta-x"},"tools":[],"system":[{"type":"text","text":"x-anthropic-billing-header: cc_version=2.1.220.test; cc_entrypoint=sdk-cli; cch=00000;"},{"type":"text","text":"system-x"}],"messages":[{"role":"user","content":[{"type":"text","text":"x"}]}],"model":"model-a"}"#.to_string(), "e5b6c"),
        ("nested model value ignored", base.replace(r#""metadata":{"user_id":"meta-x"}"#, r#""metadata":{"user_id":"meta-x","model":"a"}"#), "0601b"),
        ("nested max tokens member omitted", base.replace(r#""metadata":{"user_id":"meta-x"}"#, r#""metadata":{"user_id":"meta-x","max_tokens":2}"#), "7ee87"),
        ("top level fallbacks member omitted", base.replace(r#""stream":true}"#, r#""stream":true,"fallbacks":[{"model":"fallback-a"}]}"#), "7ee87"),
        ("nested fallbacks member omitted", base.replace(r#""metadata":{"user_id":"meta-x"}"#, r#""metadata":{"user_id":"meta-x","fallbacks":[{"model":"nested-a"}]}"#), "7ee87"),
        ("top level fallback credit token omitted", base.replace(r#""stream":true}"#, r#""stream":true,"fallback_credit_token":"a"}"#), "7ee87"),
        ("nested fallback credit token omitted", base.replace(r#""metadata":{"user_id":"meta-x"}"#, r#""metadata":{"user_id":"meta-x","fallback_credit_token":"a"}"#), "7ee87"),
        ("trailing dispatch run keeps native comma", base.replace(r#""metadata":{"user_id":"meta-x"}"#, r#""metadata":{"user_id":"meta-x","max_tokens":999,"fallbacks":[{"model":"fallback-model"}]}"#), "4589b"),
        ("model before trailing dispatch run", base.replace(r#""metadata":{"user_id":"meta-x"}"#, r#""metadata":{"user_id":"meta-x","model":"nested-model","max_tokens":999,"fallbacks":[{"model":"fallback-model"}],"fallback_credit_token":"not-a-real-token"}"#), "2d312"),
        ("model splits dispatch runs", base.replace(r#""metadata":{"user_id":"meta-x"}"#, r#""metadata":{"user_id":"meta-x","max_tokens":999,"model":"nested-model","fallbacks":[{"model":"fallback-model"}]}"#), "0601b"),
        ("ordinary nested member remains", base.replace(r#""metadata":{"user_id":"meta-x"}"#, r#""metadata":{"user_id":"meta-x","plain":"a"}"#), "8d74c"),
        ("billing block only", r#"{"system":[{"type":"text","text":"x-anthropic-billing-header: cc_version=2.1.220.test; cc_entrypoint=sdk-cli; cch=00000;"}]}"#.to_string(), "f2edb"),
    ];

    for (name, body_str, want) in tests {
        let mut bytes = body_str.into_bytes();
        let got = sign_anthropic_messages_body(&mut bytes)
            .unwrap_or_else(|e| panic!("failed vector {name}: {e}"));
        assert_eq!(got, want, "vector {name} failed");
    }
}
