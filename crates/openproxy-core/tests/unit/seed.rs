use super::*;

#[test]
fn a_narrower_stored_value_is_detected_as_stale() {
    // The exact shape the NVIDIA embedding rows were left in by the old
    // inference: text-only, while the model also takes images.
    assert!(modalities_are_stale(
        Some(r#"["text"]"#),
        r#"["text","image"]"#
    ));
}

#[test]
fn an_already_wide_value_is_not_stale() {
    assert!(!modalities_are_stale(
        Some(r#"["text","image"]"#),
        r#"["text","image"]"#
    ));
}

#[test]
fn a_deliberately_narrowed_value_is_never_widened() {
    // The guard that keeps this safe: a stored value the inference does not
    // cover is a choice, not staleness, and must survive.
    assert!(!modalities_are_stale(
        Some(r#"["text","audio"]"#),
        r#"["text","image"]"#
    ));
}

#[test]
fn a_missing_or_unparseable_value_is_not_stale() {
    assert!(!modalities_are_stale(None, r#"["text"]"#));
    assert!(!modalities_are_stale(Some("not json"), r#"["text"]"#));
    assert!(!modalities_are_stale(Some(r#"["text"]"#), "not json"));
}
use openproxy_db::conn::DbPool;

use std::path::PathBuf;

/// In-process pool: temp dir on disk with migrations applied.
fn fresh_pool() -> (DbPool, PathBuf) {
    let pool = DbPool::test_pool_with_prefix("openproxy-seed-test").expect("open pool");
    let path = pool.path().to_path_buf();
    (pool, path)
}

#[test]
fn seeds_all_on_empty_db() {
    let (pool, _path) = fresh_pool();
    let conn = pool.writer();
    let n = seed_builtin_providers(&conn).expect("seed");
    // `embed-engine` adds the native EmbeddingGemma adapter; core forwards
    // the flag to adapters, so it is a faithful proxy for the adapter count.
    let expected = if cfg!(feature = "embed-engine") {
        27
    } else {
        26
    };
    assert_eq!(n, expected, "first call inserts every builtin");

    // all twenty-six present and reachable by id
    for id in [
        "atomesus",
        "openrouter",
        "minimax",
        "opencode-zen",
        "opencode-go",
        "ollama-cloud",
        "nous-research",
        "nvidia-nim",
        "kilocode",
        "gemini",
        "horde",
        "antigravity",
        "codex",
        "kiro",
        "cloudflare-workers-ai",
        "cline",
        "codebuddy",
        "vercel-gateway",
        "commandcodego",
        "zai",
        "typesafe",
        "laya",
        "claude-code",
        "eac",
        "devin",
        "river-pilot",
    ] {
        let p = providers::get(&conn, &ProviderId::new(id))
            .expect("get")
            .unwrap_or_else(|| panic!("{id} not seeded"));
        assert_eq!(p.id.as_str(), id);
    }
}

#[test]
fn second_call_is_a_no_op() {
    let (pool, _path) = fresh_pool();
    let conn = pool.writer();
    let first = seed_builtin_providers(&conn).expect("first");
    // `embed-engine` adds the native EmbeddingGemma adapter; core forwards
    // the flag to adapters, so it is a faithful proxy for the adapter count.
    let expected = if cfg!(feature = "embed-engine") {
        27
    } else {
        26
    };
    assert_eq!(first, expected);

    // running again must not insert more rows
    let second = seed_builtin_providers(&conn).expect("second");
    assert_eq!(second, 0, "no new rows on second call");

    let count = providers::list(&conn).expect("list").len();
    assert_eq!(count, expected, "no extra rows on second call");
}

#[test]
fn partial_state_only_seeds_missing() {
    let (pool, _path) = fresh_pool();
    let conn = pool.writer();
    // pre-seed one of the builtins manually
    providers::create(
        &conn,
        providers::NewProvider {
            id: &ProviderId::new("openrouter"),
            name: "Custom name override",
            base_url: "https://example.test",
            auth_type: AuthType::Bearer,
            format: ProviderFormat::Openai,
            extra_headers_json: None,
            auto_activate_keyword: None,
            rate_limit_scope: crate::providers::RateLimitScope::Account,
        },
    )
    .expect("pre-seed");

    let n = seed_builtin_providers(&conn).expect("seed");
    let expected = if cfg!(feature = "embed-engine") {
        27
    } else {
        26
    };
    assert_eq!(n, expected - 1, "only the missing ones");

    // the pre-seeded row's name was not overwritten
    let p = providers::get(&conn, &ProviderId::new("openrouter"))
        .expect("get")
        .unwrap();
    assert_eq!(&*p.name, "Custom name override", "existing row untouched");
}

#[test]
fn auth_and_format_match_table() {
    let (pool, _path) = fresh_pool();
    let conn = pool.writer();
    seed_builtin_providers(&conn).expect("seed");

    let atomesus = providers::get(&conn, &ProviderId::new("atomesus"))
        .expect("get")
        .unwrap();
    assert_eq!(atomesus.auth_type, AuthType::Bearer);
    assert_eq!(atomesus.format, ProviderFormat::Atomesus);

    let openrouter = providers::get(&conn, &ProviderId::new("openrouter"))
        .expect("get")
        .unwrap();
    assert_eq!(openrouter.auth_type, AuthType::Bearer);
    assert_eq!(openrouter.format, ProviderFormat::Openai);

    let minimax = providers::get(&conn, &ProviderId::new("minimax"))
        .expect("get")
        .unwrap();
    assert_eq!(minimax.auth_type, AuthType::OAuth);
    assert_eq!(minimax.format, ProviderFormat::Anthropic);

    let zen = providers::get(&conn, &ProviderId::new("opencode-zen"))
        .expect("get")
        .unwrap();
    assert_eq!(zen.auth_type, AuthType::Bearer);
    assert_eq!(zen.format, ProviderFormat::Mixed);

    let vercel = providers::get(&conn, &ProviderId::new("vercel-gateway"))
        .expect("get")
        .unwrap();
    assert_eq!(vercel.auth_type, AuthType::Bearer);
    assert_eq!(vercel.format, ProviderFormat::Openai);
    assert_eq!(&*vercel.name, "Vercel Gateway");

    let ollama = providers::get(&conn, &ProviderId::new("ollama-cloud"))
        .expect("get")
        .unwrap();
    assert_eq!(ollama.auth_type, AuthType::Bearer);
    assert_eq!(ollama.format, ProviderFormat::Openai);

    let gemini = providers::get(&conn, &ProviderId::new("gemini"))
        .expect("get")
        .unwrap();
    assert_eq!(gemini.auth_type, AuthType::GoogApiKey);
    assert_eq!(gemini.format, ProviderFormat::Gemini);

    let antigravity = providers::get(&conn, &ProviderId::new("antigravity"))
        .expect("get")
        .unwrap();
    assert_eq!(antigravity.auth_type, AuthType::OAuth);
    assert_eq!(antigravity.format, ProviderFormat::Gemini);

    let codex = providers::get(&conn, &ProviderId::new("codex"))
        .expect("get")
        .unwrap();
    assert_eq!(codex.auth_type, AuthType::OAuth);
    assert_eq!(codex.format, ProviderFormat::Responses);
    let kiro = providers::get(&conn, &ProviderId::new("kiro"))
        .expect("get")
        .unwrap();
    assert_eq!(kiro.auth_type, AuthType::OAuth);
    assert_eq!(kiro.format, ProviderFormat::Openai);

    let commandcode = providers::get(&conn, &ProviderId::new("commandcodego"))
        .expect("get")
        .unwrap();
    assert_eq!(commandcode.auth_type, AuthType::Bearer);
    assert_eq!(commandcode.format, ProviderFormat::CommandCodeGo);

    let zai = providers::get(&conn, &ProviderId::new("zai"))
        .expect("get")
        .unwrap();
    assert_eq!(zai.auth_type, AuthType::OAuth);
    assert_eq!(zai.format, ProviderFormat::Anthropic);

    let typesafe = providers::get(&conn, &ProviderId::new("typesafe"))
        .expect("get")
        .unwrap();
    assert_eq!(typesafe.auth_type, AuthType::Bearer);
    assert_eq!(typesafe.format, ProviderFormat::SystemOne);

    let laya = providers::get(&conn, &ProviderId::new("laya"))
        .expect("get")
        .unwrap();
    assert_eq!(laya.auth_type, AuthType::None);
    assert_eq!(laya.format, ProviderFormat::SystemOne);

    let codebuddy = providers::get(&conn, &ProviderId::new("codebuddy"))
        .expect("get")
        .unwrap();
    assert_eq!(codebuddy.auth_type, AuthType::OAuth);
    assert_eq!(codebuddy.format, ProviderFormat::Openai);

    let claude_code = providers::get(&conn, &ProviderId::new("claude-code"))
        .expect("get")
        .unwrap();
    assert_eq!(claude_code.auth_type, AuthType::OAuth);
    assert_eq!(claude_code.format, ProviderFormat::Anthropic);
}

#[test]
fn builtin_provider_ids_lists_all() {
    let ids = builtin_provider_ids();
    let expected = if cfg!(feature = "embed-engine") {
        27
    } else {
        26
    };
    assert_eq!(ids.len(), expected);
    assert!(ids.contains(&"claude-code"));
    assert!(ids.contains(&"atomesus"));
    assert!(ids.contains(&"openrouter"));
    assert!(ids.contains(&"minimax"));
    assert!(ids.contains(&"opencode-zen"));
    assert!(ids.contains(&"ollama-cloud"));
    assert!(ids.contains(&"nous-research"));
    assert!(ids.contains(&"nvidia-nim"));
    assert!(ids.contains(&"kilocode"));
    assert!(ids.contains(&"gemini"));
    assert!(ids.contains(&"horde"));
    assert!(ids.contains(&"antigravity"));
    assert!(ids.contains(&"codex"));
    assert!(ids.contains(&"kiro"));
    assert!(ids.contains(&"cloudflare-workers-ai"));
    assert!(ids.contains(&"cline"));
    assert!(ids.contains(&"codebuddy"));
    assert!(ids.contains(&"vercel-gateway"));
    assert!(ids.contains(&"commandcodego"));
    assert!(ids.contains(&"zai"));
    assert!(ids.contains(&"typesafe"));
    assert!(ids.contains(&"laya"));
    if cfg!(feature = "embed-engine") {
        assert!(ids.contains(&"embeddinggemma"));
    }
    assert!(ids.contains(&"eac"));
}

#[test]
fn is_builtin_matches_list() {
    for id in builtin_provider_ids() {
        assert!(is_builtin(id), "{id} should be marked built-in");
    }
    // the predicate must reject custom ids (the same string
    // `create_provider` uses) and partial prefixes like "openrouter-x"
    for not_builtin in ["my-custom", "OpenRouter", "OPENROUTER", "openrouter-x", ""] {
        assert!(
            !is_builtin(not_builtin),
            "{not_builtin} should NOT be marked built-in"
        );
    }
}
