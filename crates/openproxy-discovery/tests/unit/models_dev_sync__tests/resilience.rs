use rusqlite::Connection;

use super::create_sync_table;
use crate::models_dev_sync::upsert::upsert_models_dev;

#[test]
fn streaming_upsert_skips_malformed_models_and_non_string_npm_without_rollback() {
    let conn = Connection::open_in_memory().unwrap();
    create_sync_table(&conn);

    let payload = r#"{
        "openai": {
            "npm": 12345,
            "models": {
                "gpt-4o-mini": {
                    "id": "gpt-4o-mini",
                    "tool_call": true,
                    "limit": { "context": 128000, "output": 16384 },
                    "cost": { "input": 0.15, "output": 0.60 },
                    "modalities": { "input": ["text", "image"], "output": ["text"] }
                }
            }
        },
        "anthropic": {
            "npm": "@ai-sdk/anthropic",
            "models": {
                "claude-3-5-sonnet": {
                    "id": "claude-3-5-sonnet",
                    "tool_call": true,
                    "limit": { "context": 200000, "output": 8192 },
                    "cost": { "input": 3.0, "output": 15.0 }
                },
                "broken-model": {
                    "id": "broken-model",
                    "cost": { "input": "not-a-number" }
                },
                "meta": "ignore-me"
            }
        }
    }"#;

    let upserted = upsert_models_dev(payload.as_bytes(), &conn).expect(
        "streaming upsert must tolerate non-string npm, malformed models, and non-object entries",
    );
    assert!(
        upserted >= 2,
        "expected at least 2 valid models upserted, got {upserted}"
    );
    assert!(
        conn.is_autocommit(),
        "transaction must be committed, not left open"
    );

    let gpt_present: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM model_capabilities_sync WHERE model_id = 'gpt-4o-mini'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(
        gpt_present >= 1,
        "valid model under non-string npm provider must be inserted"
    );

    let claude_present: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM model_capabilities_sync WHERE model_id = 'claude-3-5-sonnet'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(claude_present >= 1, "valid sibling model must be inserted");

    let broken_present: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM model_capabilities_sync WHERE model_id = 'broken-model'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(broken_present, 0, "malformed model must be skipped");
}
