use super::{TEST_JSON, create_sync_table};
use crate::models_dev_sync::*;
use rusqlite::Connection;

/// `subq-savant*` on OpenCode Go/Zen routes to Responses with reasoning on,
/// even when the feed omits or disables the flags.
#[test]
fn test_models_dev_sync_subq_savant_uses_responses() {
    let mut conn = Connection::open_in_memory().unwrap();
    openproxy_db::migrations::run(&mut conn).unwrap();
    conn.execute_batch(
        r#"INSERT INTO providers (id, name, base_url, auth_type, format) VALUES
            ('opencode-go', 'Go', 'https://example.test', 'bearer', 'mixed'),
            ('other', 'Other', 'https://example.test', 'bearer', 'mixed');
           INSERT INTO models (provider_id, model_id, target_format, capabilities_json) VALUES
            ('opencode-go', 'subq-savant-1.4-free', 'openai', '{"vision":true}'),
            ('other', 'subq-savant-1.4', 'openai', '{"vision":true}');"#,
    )
    .unwrap();
    let full = br#"{
        "opencode-go": {"npm":"@ai-sdk/openai-compatible", "models": {
            "subq-savant-1.4-free":{"id":"subq-savant-1.4-free","provider":{"npm":"@ai-sdk/openai"},"reasoning":true}
        }},
        "other": {"npm":"@ai-sdk/openai-compatible", "models": {
            "subq-savant-1.4":{"id":"subq-savant-1.4","reasoning":false,"tool_call":true}
        }}
    }"#;
    let partial = br#"{
        "opencode-go": {"npm":"@ai-sdk/openai-compatible", "models": {
            "subq-savant-1.4-free":{"id":"subq-savant-1.4-free","reasoning":false}
        }}
    }"#;
    for payload in [full.as_slice(), partial.as_slice()] {
        upsert_models_dev(payload, &conn).unwrap();
        enrich_models_from_sync(&conn).unwrap();
        let row: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM models WHERE provider_id = 'opencode-go'
                 AND model_id = 'subq-savant-1.4-free' AND target_format = 'responses'
                 AND json_type(capabilities_json, '$.reasoning') = 'true'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(row, 1);
        let cached: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM model_capabilities_sync
                 WHERE provider_id = 'opencode-go' AND model_id = 'subq-savant-1.4-free'
                   AND routing_format = 'responses' AND reasoning = 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(cached, 1);
        assert_eq!(enrich_models_from_sync(&conn).unwrap(), 0);
    }
    // The same alias on an unrelated provider is not touched by the contract.
    let other: String = conn
        .query_row(
            "SELECT target_format FROM models WHERE provider_id = 'other'
             AND model_id = 'subq-savant-1.4'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(other, "openai");
}

#[test]
fn upsert_parses_nested_format_and_stores_pricing() {
    let conn = Connection::open_in_memory().unwrap();
    create_sync_table(&conn);

    let count = upsert_models_dev(TEST_JSON.as_bytes(), &conn).unwrap();
    assert_eq!(
        count, 6,
        "should upsert 6 rows (4 opencode+opencode-zen, 2 google+gemini)"
    );
}

#[test]
fn lookup_with_db_exact_match_returns_pricing() {
    let conn = Connection::open_in_memory().unwrap();
    create_sync_table(&conn);

    upsert_models_dev(TEST_JSON.as_bytes(), &conn).unwrap();

    let price = crate::pricing::lookup_with_db(&conn, "gemini", "gemini-2.5-pro");
    assert!(price.is_some(), "glm should have pricing");
    let p = price.unwrap();
    assert!((p.input_per_1m - 1.25).abs() < 1e-9);
    assert!((p.output_per_1m - 10.0).abs() < 1e-9);
}

#[test]
fn lookup_with_db_fuzzy_free_suffix_fallback() {
    let conn = Connection::open_in_memory().unwrap();
    create_sync_table(&conn);

    upsert_models_dev(TEST_JSON.as_bytes(), &conn).unwrap();

    let price = crate::pricing::lookup_with_db(&conn, "opencode-zen", "deepseek-v4-flash");
    assert!(
        price.is_some(),
        "deepseek-v4-flash should have pricing via exact match"
    );
    let p = price.unwrap();
    assert!(
        (p.input_per_1m - 0.14).abs() < 1e-9,
        "paid model should be $0.14, got {}",
        p.input_per_1m
    );

    let price = crate::pricing::lookup_with_db(&conn, "opencode-zen", "deepseek-v4-flash-free");
    assert!(price.is_some());
    let p = price.unwrap();
    assert!(
        (p.input_per_1m - 0.14).abs() < 1e-9,
        "free-tagged model should map to real model tariff $0.14, got {}",
        p.input_per_1m
    );

    let price =
        crate::pricing::lookup_with_db(&conn, "opencode-zen", "deepseek-v4-flash-free-trial");
    assert!(
        price.is_some(),
        "fuzzy fallback should strip -free-trial and match"
    );
    let p = price.unwrap();
    assert!((p.input_per_1m - 0.14).abs() < 1e-9);

    assert!(crate::pricing::lookup_with_db(&conn, "opencode-zen", "no-such-model").is_none());
}

#[test]
fn lookup_with_db_falls_back_to_static_table() {
    let conn = Connection::open_in_memory().unwrap();
    create_sync_table(&conn);

    let price = crate::pricing::lookup_with_db(&conn, "openrouter", "openai/gpt-4o");
    assert!(price.is_some(), "should fall back to static table");
    let p = price.unwrap();
    assert!((p.input_per_1m - 2.5).abs() < 1e-9);
}

#[test]
fn lookup_with_db_normalized_matches_date_suffix() {
    let conn = Connection::open_in_memory().unwrap();
    create_sync_table(&conn);

    let json = r#"{
        "anthropic": {
            "id": "anthropic",
            "models": {
                "claude-3-5-sonnet": {
                    "id": "claude-3-5-sonnet",
                    "tool_call": true,
                    "reasoning": false,
                    "structured_output": true,
                    "limit": { "context": 200000, "output": 8192 },
                    "cost": { "input": 3.0, "output": 15.0, "cache_read": 0.3 },
                    "family": "claude-3.5",
                    "status": "active"
                }
            }
        }
    }"#;
    upsert_models_dev(json.as_bytes(), &conn).unwrap();

    let price =
        crate::pricing::lookup_with_db(&conn, "openrouter", "anthropic/claude-3-5-sonnet-20241022");
    assert!(
        price.is_some(),
        "normalized lookup should match the date-suffixed model"
    );
    let p = price.unwrap();
    assert!(
        (p.input_per_1m - 3.0).abs() < 1e-9,
        "expected $3.0/1M from claude-3-5-sonnet, got {}",
        p.input_per_1m
    );
    assert!((p.output_per_1m - 15.0).abs() < 1e-9);
}

#[test]
fn enrich_via_normalized_matches_date_suffix() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE models (
             provider_id         TEXT NOT NULL,
             model_id            TEXT NOT NULL,
             context_length      INTEGER,
             max_output_tokens   INTEGER,
             capabilities_json   TEXT,
             family              TEXT,
             input_modalities_json TEXT,
             output_modalities_json TEXT,
             model_type          TEXT NOT NULL DEFAULT 'chat',
             target_format       TEXT NOT NULL DEFAULT 'openai',
             custom              INTEGER NOT NULL DEFAULT 0,
             model_id_normalized TEXT,
             UNIQUE(provider_id, model_id)
         );",
    )
    .unwrap();
    create_sync_table(&conn);

    let json = r#"{
        "anthropic": {
            "id": "anthropic",
            "models": {
                "claude-3-5-sonnet": {
                    "id": "claude-3-5-sonnet",
                    "tool_call": true,
                    "reasoning": false,
                    "structured_output": true,
                    "limit": { "context": 200000, "output": 8192 },
                    "cost": { "input": 3.0, "output": 15.0, "cache_read": 0.3 },
                    "family": "claude-3.5",
                    "status": "active"
                }
            }
        }
    }"#;
    upsert_models_dev(json.as_bytes(), &conn).unwrap();

    let normalized =
        crate::model_normalize::normalize_model_id("anthropic/claude-3-5-sonnet-20241022");
    conn.execute(
        "INSERT INTO models (provider_id, model_id, context_length, custom, model_id_normalized) \
         VALUES ('openrouter', 'anthropic/claude-3-5-sonnet-20241022', 128000, 0, ?1)",
        rusqlite::params![&normalized],
    )
    .unwrap();

    let touched = enrich_models_from_sync(&conn).unwrap();
    assert!(touched >= 1, "enrichment should touch at least one row");

    let ctx: i64 = conn
        .query_row(
            "SELECT context_length FROM models \
             WHERE provider_id = 'openrouter' \
               AND model_id = 'anthropic/claude-3-5-sonnet-20241022'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        ctx, 200_000,
        "context_length should be refreshed to models.dev's 200000, got {ctx}"
    );
}

#[test]
fn enrich_translates_video_modalities_into_type_and_caps() {
    // models.dev expresses video only through `modalities.input`/`output`.
    // The enrichment must translate a video-only output into
    // `model_type = 'video'` and a `video` flag in `capabilities_json`.
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE models (
             provider_id         TEXT NOT NULL,
             model_id            TEXT NOT NULL,
             context_length      INTEGER,
             max_output_tokens   INTEGER,
             capabilities_json   TEXT,
             family              TEXT,
             input_modalities_json TEXT,
             output_modalities_json TEXT,
             model_type          TEXT NOT NULL DEFAULT 'chat',
             target_format       TEXT NOT NULL DEFAULT 'openai',
             custom              INTEGER NOT NULL DEFAULT 0,
             model_id_normalized TEXT,
             UNIQUE(provider_id, model_id)
         );",
    )
    .unwrap();
    create_sync_table(&conn);

    let json = r#"{
        "someprovider": {
            "id": "someprovider",
            "models": {
                "vidgen-x1": {
                    "id": "vidgen-x1",
                    "limit": { "context": 8192, "output": 0 },
                    "modalities": {
                        "input": ["text", "image"],
                        "output": ["video"]
                    }
                }
            }
        }
    }"#;
    upsert_models_dev(json.as_bytes(), &conn).unwrap();

    // A non-custom models row whose normalized id matches the sync row.
    let normalized = crate::model_normalize::normalize_model_id("vidgen-x1");
    conn.execute(
        "INSERT INTO models (provider_id, model_id, custom, model_id_normalized) \
         VALUES ('someprovider', 'vidgen-x1', 0, ?1)",
        rusqlite::params![&normalized],
    )
    .unwrap();

    let touched = enrich_models_from_sync(&conn).unwrap();
    assert!(touched >= 1);

    let (model_type, caps_json, out_mods): (String, Option<String>, Option<String>) = conn
        .query_row(
            "SELECT model_type, capabilities_json, output_modalities_json FROM models \
             WHERE provider_id = 'someprovider' AND model_id = 'vidgen-x1'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();

    assert_eq!(model_type, "video", "video-only output must map to 'video'");
    let caps_json = caps_json.expect("capabilities_json must be patched");
    let caps: serde_json::Value = serde_json::from_str(&caps_json).unwrap();
    assert_eq!(
        caps.get("video"),
        Some(&serde_json::json!(1)),
        "video flag translated from modalities: {caps_json}"
    );
    assert_eq!(out_mods.as_deref(), Some(r#"["video"]"#));
}

#[test]
fn test_resolved_provider_map_uses_adapter_metadata() {
    let map = &*RESOLVED_PROVIDER_MAP;

    let google_mapped = map.get("google").expect("google must be mapped");
    assert!(google_mapped.iter().any(|s| &**s == "gemini"));

    let minimax_mapped = map.get("minimax").expect("minimax must be mapped");
    assert!(minimax_mapped.iter().any(|s| &**s == "minimax"));
    assert!(minimax_mapped.iter().any(|s| &**s == "minimax-cn"));

    let openai_mapped = map.get("openai").expect("openai must be mapped");
    assert!(openai_mapped.iter().any(|s| &**s == "openrouter"));

    let anthropic_mapped = map.get("anthropic").expect("anthropic must be mapped");
    assert!(anthropic_mapped.iter().any(|s| &**s == "openrouter"));

    let meta_mapped = map.get("meta").expect("meta must be mapped");
    assert!(meta_mapped.iter().any(|s| &**s == "openrouter"));

    let nvidia_mapped = map.get("nvidia").expect("nvidia must be mapped");
    assert!(nvidia_mapped.iter().any(|s| &**s == "nvidia-nim"));

    let opencode_mapped = map.get("opencode").expect("opencode must be mapped");
    assert!(opencode_mapped.iter().any(|s| &**s == "opencode-zen"));

    let opencode_go_mapped = map.get("opencode-go").expect("opencode-go must be mapped");
    assert!(opencode_go_mapped.iter().any(|s| &**s == "opencode-go"));
}

#[test]
fn test_models_dev_sync_persists_and_enriches_routing_format() {
    let conn = Connection::open_in_memory().unwrap();
    create_sync_table(&conn);

    let test_json = r#"{
      "opencode": {
        "id": "opencode",
        "npm": "@ai-sdk/openai-compatible",
        "models": {
          "claude-sonnet-4-6": {
            "id": "claude-sonnet-4-6",
            "provider": { "npm": "@ai-sdk/anthropic" },
            "limit": { "context": 200000, "output": 64000 }
          },
          "gpt-5": {
            "id": "gpt-5",
            "provider": { "npm": "@ai-sdk/openai" },
            "limit": { "context": 200000, "output": 64000 }
          },
          "gemini-3-flash": {
            "id": "gemini-3-flash",
            "provider": { "npm": "@ai-sdk/google" },
            "limit": { "context": 1000000, "output": 64000 }
          },
          "deepseek-v4-flash": {
            "id": "deepseek-v4-flash",
            "limit": { "context": 1000000, "output": 64000 }
          }
        }
      }
    }"#;

    upsert_models_dev(test_json.as_bytes(), &conn).unwrap();

    let query_routing = |m_id: &str| -> Option<String> {
        conn.query_row(
            "SELECT routing_format FROM model_capabilities_sync WHERE provider_id = 'opencode-zen' AND model_id = ?1",
            [m_id],
            |r| r.get(0),
        ).unwrap()
    };

    assert_eq!(query_routing("claude-sonnet-4-6"), Some("anthropic".into()));
    assert_eq!(query_routing("gpt-5"), Some("responses".into()));
    assert_eq!(query_routing("gemini-3-flash"), Some("gemini".into()));
    assert_eq!(query_routing("deepseek-v4-flash"), Some("openai".into()));
}

#[test]
fn opencode_muse_ember_survives_partial_and_cross_provider_syncs() {
    let mut conn = Connection::open_in_memory().unwrap();
    openproxy_db::migrations::run(&mut conn).unwrap();
    conn.execute_batch(
        r#"INSERT INTO providers (id, name, base_url, auth_type, format) VALUES
            ('opencode-go', 'Go', 'https://example.test', 'bearer', 'mixed'),
            ('opencode-zen', 'Zen', 'https://example.test', 'bearer', 'mixed');
           INSERT INTO models (provider_id, model_id, target_format, capabilities_json) VALUES
            ('opencode-go', 'muse-ember-1.1-free', 'openai', '{"reasoning":false}'),
            ('opencode-zen', 'muse-ember-1.0', 'openai', NULL),
            ('opencode-zen', 'muse-ember-2-preview-free', 'responses', '{"reasoning":true}');"#,
    )
    .unwrap();

    let full = br#"{
        "opencode": {"npm":"@ai-sdk/openai-compatible", "models": {
            "muse-ember-1.0":{"id":"muse-ember-1.0","provider":{"npm":"@ai-sdk/openai"},"reasoning":true}
        }},
        "opencode-go": {"models": {
            "muse-ember-1.1-free":{"id":"muse-ember-1.1-free","provider":{"npm":"@ai-sdk/openai"},"reasoning":true}
        }},
        "other": {"npm":"@ai-sdk/openai-compatible", "models": {
            "muse-ember-2-preview":{"id":"muse-ember-2-preview","reasoning":false,"tool_call":true}
        }}
    }"#;
    let partial = br#"{
        "opencode": {"npm":"@ai-sdk/openai-compatible", "models": {
            "muse-ember-1.0":{"id":"muse-ember-1.0"}
        }},
        "opencode-go": {"npm":"@ai-sdk/openai-compatible", "models": {
            "muse-ember-1.1-free":{"id":"muse-ember-1.1-free","reasoning":false}
        }}
    }"#;
    for payload in [full.as_slice(), partial.as_slice()] {
        upsert_models_dev(payload, &conn).unwrap();
        enrich_models_from_sync(&conn).unwrap();
        let matches: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM models WHERE target_format = 'responses'
             AND json_type(capabilities_json, '$.reasoning') = 'true'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(matches, 3);
        let cached: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM model_capabilities_sync
             WHERE provider_id IN ('opencode-go','opencode-zen')
               AND routing_format = 'responses' AND reasoning = 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(cached, 2);
        assert_eq!(enrich_models_from_sync(&conn).unwrap(), 0);
    }
    let fallback: bool = conn
        .query_row(
            "SELECT json_extract(m.capabilities_json, '$.tool_calling') = 1
             AND s.routing_format = 'openai' AND s.reasoning = 0
         FROM models m JOIN model_capabilities_sync s USING(model_id_normalized)
         WHERE s.provider_id = 'other'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(fallback);
}

#[test]
fn test_enrich_prioritizes_matching_provider_over_arbitrary_first() {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE models (
             provider_id         TEXT NOT NULL,
             model_id            TEXT NOT NULL,
             context_length      INTEGER,
             max_output_tokens   INTEGER,
             capabilities_json   TEXT,
             family              TEXT,
             input_modalities_json TEXT,
             output_modalities_json TEXT,
             model_type          TEXT NOT NULL DEFAULT 'chat',
             target_format       TEXT NOT NULL DEFAULT 'openai',
             custom              INTEGER NOT NULL DEFAULT 0,
             model_id_normalized TEXT,
             UNIQUE(provider_id, model_id)
         );",
    )
    .unwrap();
    create_sync_table(&conn);

    // Two sync entries with identical normalized ID:
    // 1) "opencode" with 1M context
    // 2) "nvidia-nim" with 256K context
    conn.execute(
        "INSERT INTO model_capabilities_sync (
             provider_id, model_id, model_id_normalized, context_length, max_output_tokens
         ) VALUES
         ('opencode', 'minimax-m3.1-flash', 'minimax-m3.1-flash', 1000000, 512000),
         ('nvidia-nim', 'minimaxai/minimax-m3.1-flash', 'minimax-m3.1-flash', 262144, 262144)",
        [],
    )
    .unwrap();

    // Insert model for nvidia-nim
    conn.execute(
        "INSERT INTO models (provider_id, model_id, context_length, custom, model_id_normalized)
         VALUES ('nvidia-nim', 'minimaxai/minimax-m3.1-flash', NULL, 0, 'minimax-m3.1-flash')",
        [],
    )
    .unwrap();

    let touched = enrich_models_from_sync(&conn).unwrap();
    assert!(touched >= 1);

    let ctx: i64 = conn
        .query_row(
            "SELECT context_length FROM models WHERE provider_id = 'nvidia-nim' AND model_id = 'minimaxai/minimax-m3.1-flash'",
            [],
            |r| r.get(0),
        )
        .unwrap();

    assert_eq!(
        ctx, 262_144,
        "enrichment must pick provider's own context_length (262144), not opencode's (1000000)"
    );
}

#[test]
fn catalog_aliases_preserve_exact_rates_and_release_numbers() {
    let conn = openproxy_db::testing::open_in_memory();
    let json = serde_json::json!({
        "google": {"models": {
            "gemini-4-hydrogen": {"id": "gemini-4-hydrogen", "cost": {"input": 1.5, "output": 7.5, "cache_read": 0.075}}
        }},
        "merge-gateway": {"models": {
            "gemini-4-hydrogen": {"id": "google/gemini-4-hydrogen", "cost": {"input": 9.0, "output": 10.0}},
            "deepseek-v4.1-flash": {"id": "deepseek/deepseek-v4.1-flash", "cost": {"input": 0.15, "output": 0.60}},
            "deepseek-v4.1-flash-1017": {"id": "deepseek/deepseek-v4.1-flash-1017", "cost": {"input": 0.30, "output": 0.80}}
        }},
        "zai-coding-plan": {"models": {
            "glm-5.4": {"id": "glm-5.4", "cost": {"input": 0.0, "output": 0.0}}
        }},
        "tencent-token-plan": {"models": {
            "glm-5.4": {"id": "glm-5.4", "cost": {"input": 1.19773, "output": 4.192057}}
        }}
    });
    upsert_models_dev(json.to_string().as_bytes(), &conn).unwrap();
    let lookup = |p, m| crate::pricing::lookup_with_db(&conn, p, m);
    let gemini = lookup("antigravity", "provider/Gemini 4 Hydrogen SONAR:FREE").unwrap();
    assert_eq!(gemini.input_per_1m, 1.5);
    assert_eq!(gemini.output_per_1m, 7.5);
    assert_eq!(gemini.cached_per_1m, Some(0.075));
    assert_eq!(
        lookup("antseed", "deepseek-v41-flash-free")
            .unwrap()
            .input_per_1m,
        0.15
    );
    assert_eq!(
        lookup("antseed", "deepseek-v-4.1-flash-1017")
            .unwrap()
            .input_per_1m,
        0.30
    );
    assert_eq!(lookup("zai", "GLM-5.4").unwrap().input_per_1m, 1.19773);
    // Zero-priced coding-plan rows do not shadow the real metered tariff.
    assert_eq!(
        lookup("zai-coding-plan", "glm-5.4").unwrap().input_per_1m,
        1.19773
    );
    assert!(lookup("antseed", "uncatalogued-model:free").is_none());

    // Simulate existing rows immediately after the schema migration.
    conn.execute(
        "UPDATE model_capabilities_sync SET pricing_model_key = NULL",
        [],
    )
    .unwrap();
    assert!(backfill_model_id_normalized(&conn).unwrap() >= 5);
    assert_eq!(
        lookup("antigravity", "gemini-4-hydrogen-sonar")
            .unwrap()
            .input_per_1m,
        1.5
    );
    assert_eq!(backfill_model_id_normalized(&conn).unwrap(), 0);
}

#[test]
fn kilocode_uses_exact_kilo_catalog_rate_only_for_its_own_routes() {
    let conn = openproxy_db::testing::open_in_memory();
    let json = serde_json::json!({
        "kilo": {"models": {
            "kilo-auto/free": {"id": "kilo-auto/free", "cost": {"input": 0.0, "output": 0.0}},
            "recursive/flint-v1.0:free": {"id": "recursive/flint-v1.0:free", "cost": {"input": 0.0, "output": 0.0}}
        }}
    });
    upsert_models_dev(json.to_string().as_bytes(), &conn).unwrap();
    let lookup = |p, m| crate::pricing::lookup_with_db(&conn, p, m);
    let price = lookup("kilocode", "kilo-auto/free").unwrap();
    assert_eq!((price.input_per_1m, price.output_per_1m), (0.0, 0.0));
    assert!(lookup("kilocode", "unknown/free").is_none());
    assert!(lookup("naga", "recursive/flint-v1.0:free").is_none());
    conn.execute_batch(
        "INSERT INTO usage (id, request_id, trace_id, provider_id, upstream_model_id,
                             prompt_tokens, completion_tokens, status_code, total_ms, cost_usd)
         VALUES (1, 'r', 't', 'kilocode', 'kilo-auto/free', 100, 50, 200, 1, NULL);",
    )
    .unwrap();
    openproxy_db::cost::backfill_usage_pricing(&conn).unwrap();
    let cost: Option<f64> = conn
        .query_row("SELECT cost_usd FROM usage WHERE id = 1", [], |r| r.get(0))
        .unwrap();
    assert_eq!(cost, Some(0.0));
}

#[test]
fn recompute_missing_alias_uses_cache_and_leaves_existing_amounts() {
    let conn = openproxy_db::testing::open_in_memory();
    upsert_models_dev(TEST_JSON.as_bytes(), &conn).unwrap();
    conn.execute_batch(
        "INSERT INTO usage (id, request_id, trace_id, provider_id, upstream_model_id,
                            status_code, total_ms, prompt_tokens, completion_tokens, cached_tokens, cost_usd)
         VALUES (1, 'r1', 't1', 'reseller', 'gemini-25-pro-sonar', 200, 10, 1000, 100, 800, NULL),
                (2, 'r2', 't2', 'reseller', 'gemini-25-pro-sonar', 200, 10, 1000, 100, 800, 9.0),
                (3, 'r3', 't3', 'reseller', 'unknown-model:free', 200, 10, 1000, 100, 800, NULL);",
    ).unwrap();
    assert_eq!(
        openproxy_db::cost::backfill_usage_pricing(&conn).unwrap(),
        1
    );
    let cost = |id: i64| {
        conn.query_row("SELECT cost_usd FROM usage WHERE id = ?1", [id], |r| {
            r.get::<_, Option<f64>>(0)
        })
        .unwrap()
    };
    assert!((cost(1).unwrap() - 0.00145).abs() < 1e-12);
    assert_eq!(cost(2), Some(9.0));
    assert_eq!(cost(3), None);
    assert_eq!(
        openproxy_db::cost::backfill_usage_pricing(&conn).unwrap(),
        0
    );
}

#[test]
fn enrich_custom_model_backfills_nulls_and_preserves_overrides() {
    use super::super::enrich::{enrich_models_from_sync, enrich_single_model_from_sync};

    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE models (
             id                  INTEGER PRIMARY KEY AUTOINCREMENT,
             provider_id         TEXT NOT NULL,
             model_id            TEXT NOT NULL,
             context_length      INTEGER,
             max_output_tokens   INTEGER,
             capabilities_json   TEXT,
             family              TEXT,
             input_modalities_json TEXT,
             output_modalities_json TEXT,
             model_type          TEXT NOT NULL DEFAULT 'chat',
             target_format       TEXT NOT NULL DEFAULT 'openai',
             custom              INTEGER NOT NULL DEFAULT 0,
             model_id_normalized TEXT,
             UNIQUE(provider_id, model_id)
         );",
    )
    .unwrap();
    create_sync_table(&conn);

    conn.execute(
        r#"INSERT INTO model_capabilities_sync (
             provider_id, model_id, model_id_normalized,
             context_length, max_output_tokens, vision, tool_call, reasoning,
             modalities_input, modalities_output, family
         ) VALUES (
             'concentrate', 'gpt-6.3-astra', 'gpt-6.3-astra',
             1050000, 128000, 1, 1, 1,
             '["text","image"]', '["text"]', 'gpt-astra'
         )"#,
        [],
    )
    .unwrap();

    // 1. Custom row with all NULL metadata -> should be backfilled by single-model enrich.
    conn.execute(
        "INSERT INTO models (provider_id, model_id, custom, model_id_normalized, model_type)
         VALUES ('codex', 'gpt-6.3-astra', 1, 'gpt-6.3-astra', 'chat')",
        [],
    )
    .unwrap();

    // 2. Custom row with explicit manual override -> must NOT be overwritten.
    conn.execute(
        r#"INSERT INTO models (
             provider_id, model_id, context_length, capabilities_json,
             custom, model_id_normalized, model_type
         ) VALUES (
             'custom-prov', 'gpt-6.3-astra', 64000, '{"vision":false}',
             1, 'gpt-6.3-astra', 'embedding'
         )"#,
        [],
    )
    .unwrap();

    assert_eq!(
        enrich_single_model_from_sync(&conn, "codex", "gpt-6.3-astra").unwrap(),
        1
    );

    let (ctx, caps, in_mods): (Option<i64>, Option<String>, Option<String>) = conn
        .query_row(
            "SELECT context_length, capabilities_json, input_modalities_json
             FROM models WHERE provider_id = 'codex' AND model_id = 'gpt-6.3-astra'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .unwrap();
    assert_eq!(ctx, Some(1050000));
    assert!(caps.as_deref().unwrap_or("").contains(r#""vision":1"#));
    assert_eq!(in_mods.as_deref(), Some(r#"["text","image"]"#));

    // Bulk enrich fills remaining NULLs on custom-prov without overwriting explicit overrides or model_type.
    let _ = enrich_models_from_sync(&conn).unwrap();
    let (ctx2, caps2, mtype2, family2): (Option<i64>, Option<String>, String, Option<String>) =
        conn.query_row(
            "SELECT context_length, capabilities_json, model_type, family
             FROM models WHERE provider_id = 'custom-prov' AND model_id = 'gpt-6.3-astra'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .unwrap();
    assert_eq!(ctx2, Some(64000), "manual context_length must be preserved");
    assert_eq!(
        caps2.as_deref(),
        Some(r#"{"vision":false}"#),
        "manual capabilities_json must be preserved"
    );
    assert_eq!(mtype2, "embedding", "manual model_type must be preserved");
    assert_eq!(
        family2.as_deref(),
        Some("gpt-astra"),
        "NULL family should still be backfilled"
    );
}

#[test]
fn free_tier_tags_and_aliases_resolve_to_real_metered_model_pricing() {
    let conn = openproxy_db::testing::open_in_memory();
    let json = serde_json::json!({
        "opencode-go": {"models": {
            "subq-savant-1.4-free": {"id": "subq-savant-1.4-free", "cost": {"input": 0.0, "output": 0.0, "cache_read": 0.0}}
        }},
        "subq": {"models": {
            "subq-savant-1.4": {"id": "subq-savant-1.4", "cost": {"input": 0.1, "output": 0.5, "cache_read": 0.01}},
            "subq-savant-1.5": {"id": "subq-savant-1.5", "cost": {"input": 0.1, "output": 0.5, "cache_read": 0.01}}
        }},
        "openrouter": {"models": {
            "liquid/lfm-3-1.7b:free": {"id": "liquid/lfm-3-1.7b:free", "cost": {"input": 0.0, "output": 0.0}},
            "liquid/lfm-3-1.7b": {"id": "liquid/lfm-3-1.7b", "cost": {"input": 0.08, "output": 0.2, "cache_read": 0.02}}
        }},
        "minimax": {"models": {
            "MiniMax-M3.1-Flash": {"id": "MiniMax-M3.1-Flash", "cost": {"input": 0.15, "output": 0.6, "cache_read": 0.015}}
        }},
        "minimax-coding-plan": {"models": {
            "MiniMax-M3.1-Flash-Preview": {"id": "MiniMax-M3.1-Flash-Preview", "cost": {"input": 0.0, "output": 0.0}}
        }}
    });
    upsert_models_dev(json.to_string().as_bytes(), &conn).unwrap();
    let lookup = |p, m| crate::pricing::lookup_with_db(&conn, p, m);

    // `-free` route with $0 catalog row resolves to real non-zero model price.
    let savant_free = lookup("opencode-go", "subq-savant-1.4-free").unwrap();
    assert_eq!(
        (savant_free.input_per_1m, savant_free.output_per_1m),
        (0.1, 0.5)
    );
    assert_eq!(savant_free.cached_per_1m, Some(0.01));

    // `:free` route on same provider resolves to paid counterpart.
    let lfm_free = lookup("openrouter", "liquid/lfm-3-1.7b:free").unwrap();
    assert_eq!((lfm_free.input_per_1m, lfm_free.output_per_1m), (0.08, 0.2));

    // `-Preview` suffix strips cleanly to base model when exact match is $0/missing.
    let mm_preview = lookup("minimax", "MiniMax-M3.1-Flash-Preview").unwrap();
    assert_eq!(
        (mm_preview.input_per_1m, mm_preview.output_per_1m),
        (0.15, 0.6)
    );
    assert_eq!(mm_preview.cached_per_1m, Some(0.015));

    // Canonical alias `subq-savant-latest` resolves to `subq-savant-1.5`.
    let savant_latest = lookup("subq", "subq-savant-latest").unwrap();
    assert_eq!(
        (savant_latest.input_per_1m, savant_latest.output_per_1m),
        (0.1, 0.5)
    );

    // Verified static decision model tariffs.
    let dec1 = lookup("gemini", "gemini-decision-1").unwrap();
    assert_eq!((dec1.input_per_1m, dec1.output_per_1m), (0.10, 0.0));
    let dec2 = lookup("gemini", "gemini-decision-2").unwrap();
    assert_eq!((dec2.input_per_1m, dec2.output_per_1m), (0.10, 0.0));
    let mdec = lookup("inceptionlabs", "mercury-decide").unwrap();
    assert_eq!((mdec.input_per_1m, mdec.output_per_1m), (0.02, 0.0));
}
