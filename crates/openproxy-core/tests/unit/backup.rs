use super::*;
use openproxy_db::MasterKey;
use openproxy_types::backup::{
    BACKUP_FORMAT_VERSION, BackupApiKey, BackupBundle, BackupPayload, RestoreOptions,
};
use rusqlite::Connection;
use std::collections::BTreeMap;

fn setup_test_db() -> Connection {
    openproxy_db::testing::open_in_memory()
}

#[test]
fn test_export_validate_restore_unencrypted_roundtrip() {
    let master_key = MasterKey::generate().unwrap();
    let src_conn = setup_test_db();

    // Seed some data in source DB
    src_conn
        .execute(
            "INSERT INTO providers (id, name, base_url, auth_type, format, rate_limit_scope) \
             VALUES ('test_prov', 'Test Provider', 'https://api.test.com', 'bearer', 'openai', 'account')",
            [],
        )
        .unwrap();

    let enc_key = master_key.encrypt("sk-secret-12345").unwrap();
    src_conn
        .execute(
            "INSERT INTO accounts (id, provider_id, api_key_encrypted, label, priority, health_status) \
             VALUES (1, 'test_prov', ?1, 'Primary Key', 100, 'healthy')",
            rusqlite::params![enc_key],
        )
        .unwrap();

    src_conn
        .execute(
            "INSERT INTO models (id, provider_id, model_id, display_name, target_format, active) \
             VALUES (1, 'test_prov', 'test-model-1', 'Test Model 1', 'openai', 1)",
            [],
        )
        .unwrap();

    src_conn
        .execute(
            "INSERT INTO combos (id, name, strategy) VALUES (1, 'smart-combo', 'priority')",
            [],
        )
        .unwrap();

    src_conn
        .execute(
            "INSERT INTO combo_targets (id, combo_id, provider_id, account_id, model_row_id, priority_order, active) \
             VALUES (1, 1, 'test_prov', 1, 1, 1, 1)",
            [],
        )
        .unwrap();

    src_conn
        .execute(
            "INSERT INTO api_keys (id, key_hash, key_prefix, label, scopes_json, is_active) \
             VALUES (1, 'hash123', 'op_live_test', 'Dev Key', '[\"chat\"]', 1)",
            [],
        )
        .unwrap();

    src_conn
        .execute(
            "INSERT INTO app_config (key, value, updated_at) VALUES ('recording_ttl_secs', '600', 123456789)",
            [],
        )
        .unwrap();

    // 1. Export without passphrase (plain JSON)
    let bundle = export_backup(&src_conn, &master_key, None, true).unwrap();
    assert!(!bundle.encrypted);
    let payload = bundle.payload.as_ref().unwrap();
    assert_eq!(payload.providers.len(), 1); // 'test_prov'
    assert_eq!(payload.accounts.len(), 1);
    assert_eq!(
        payload.accounts[0].api_key.as_deref(),
        Some("sk-secret-12345")
    );
    assert_eq!(payload.models.len(), 1);
    assert_eq!(payload.combos.len(), 1);
    assert_eq!(payload.combo_targets.len(), 1);
    assert_eq!(payload.api_keys.len(), 1);
    assert_eq!(payload.app_config.len(), 1);

    // 2. Validate
    let summary = validate_backup(&bundle, None).unwrap();
    assert_eq!(summary.accounts_count, 1);
    assert_eq!(summary.combos_count, 1);
    assert!(summary.warnings.is_empty());

    // 3. Restore into a new database with a different master key
    let target_master_key = MasterKey::generate().unwrap();
    let mut dst_conn = setup_test_db();

    let report = restore_backup(
        &mut dst_conn,
        &target_master_key,
        &bundle,
        &RestoreOptions::default(),
        None,
    )
    .unwrap();

    assert!(report.success);
    assert_eq!(report.accounts_restored, 1);
    assert_eq!(report.combos_restored, 1);

    // Verify restored account in destination database can be decrypted by target master key
    let enc_key_restored: Vec<u8> = dst_conn
        .query_row(
            "SELECT api_key_encrypted FROM accounts WHERE id = 1",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let decrypted_key = target_master_key.decrypt(&enc_key_restored).unwrap();
    assert_eq!(decrypted_key, "sk-secret-12345");

    // Verify combo targets exist
    let target_count: i64 = dst_conn
        .query_row("SELECT COUNT(*) FROM combo_targets", [], |r| r.get(0))
        .unwrap();
    assert_eq!(target_count, 1);
}

#[test]
fn test_export_encrypted_with_passphrase_roundtrip() {
    let master_key = MasterKey::generate().unwrap();
    let src_conn = setup_test_db();

    src_conn
        .execute(
            "INSERT INTO providers (id, name, base_url, auth_type, format, rate_limit_scope) \
             VALUES ('prov_enc', 'Encrypted Prov', 'https://api.test.com', 'bearer', 'openai', 'account')",
            [],
        )
        .unwrap();

    let bundle = export_backup(&src_conn, &master_key, Some("passphrase-xyz"), false).unwrap();
    assert!(bundle.encrypted);
    assert!(bundle.payload.is_none());
    assert!(bundle.ciphertext.is_some());

    // Validate without passphrase fails
    assert!(validate_backup(&bundle, None).is_err());

    // Validate with wrong passphrase fails
    assert!(validate_backup(&bundle, Some("wrong-pass")).is_err());

    // Validate with correct passphrase succeeds
    let summary = validate_backup(&bundle, Some("passphrase-xyz")).unwrap();
    assert_eq!(summary.providers_count, 1);

    // Restore with correct passphrase into new DB
    let target_master_key = MasterKey::generate().unwrap();
    let mut dst_conn = setup_test_db();
    let opts = RestoreOptions {
        passphrase: Some("passphrase-xyz".to_string()),
        mode: None,
    };

    let report = restore_backup(&mut dst_conn, &target_master_key, &bundle, &opts, None).unwrap();
    assert!(report.success);
    assert_eq!(report.providers_restored, 1);
}

#[test]
fn test_automatic_backup_extra_columns_and_extra_tables() {
    let master_key = MasterKey::generate().unwrap();
    let src_conn = setup_test_db();

    // Simulate a new migration adding an unknown column to providers
    src_conn
        .execute_batch(
            "ALTER TABLE providers ADD COLUMN future_setting TEXT DEFAULT 'default_future';",
        )
        .unwrap();

    // Simulate an unlisted custom table AND an allowlisted extra config table
    src_conn
        .execute_batch(
            "CREATE TABLE custom_plugin_config (
                plugin_id TEXT PRIMARY KEY,
                config_json TEXT NOT NULL
            );
            INSERT INTO custom_plugin_config VALUES ('my_plugin', '{\"enabled\": true}');
            INSERT OR REPLACE INTO analytics_pricing_references (route_provider_id, route_model_id, catalog_provider_id, catalog_model_id, note)
            VALUES ('prov_route', 'ref-model-1', 'openai', 'gpt-4o', 'test ref');",
        )
        .unwrap();

    src_conn
        .execute(
            "INSERT INTO providers (id, name, base_url, auth_type, format, rate_limit_scope, future_setting) \
             VALUES ('test_prov_fut', 'Future Prov', 'https://api.test.com', 'bearer', 'openai', 'account', 'custom_value_42')",
            [],
        )
        .unwrap();

    let bundle = export_backup(&src_conn, &master_key, None, true).unwrap();
    let payload = bundle.payload.as_ref().unwrap();

    // 1. Verify future_setting was captured automatically in extra_fields
    let prov = payload
        .providers
        .iter()
        .find(|p| p.id.as_str() == "test_prov_fut")
        .expect("provider present");
    assert_eq!(
        prov.extra_fields.get("future_setting"),
        Some(&serde_json::Value::String("custom_value_42".into()))
    );

    // 2. Verify allowlisted extra table is captured, while unlisted/financial tables are excluded
    assert!(
        payload
            .extra_tables
            .contains_key("analytics_pricing_references")
    );
    assert!(
        !payload.extra_tables.contains_key("custom_plugin_config"),
        "unlisted tables must be excluded by EXTRA_TABLE_ALLOWLIST"
    );
    assert!(
        !payload.extra_tables.contains_key("credit_tiers"),
        "credit_tiers must never be exported in extra_tables"
    );

    // 3. Restore into a destination DB that also has the schema
    let mut dst_conn = setup_test_db();
    dst_conn
        .execute_batch(
            "ALTER TABLE providers ADD COLUMN future_setting TEXT DEFAULT 'default_future';
             CREATE TABLE custom_plugin_config (
                plugin_id TEXT PRIMARY KEY,
                config_json TEXT NOT NULL
             );",
        )
        .unwrap();

    let dst_master = MasterKey::generate().unwrap();
    let report = restore_backup(
        &mut dst_conn,
        &dst_master,
        &bundle,
        &RestoreOptions::default(),
        None,
    )
    .unwrap();
    assert!(report.success);

    // Verify extra column was restored
    let restored_val: String = dst_conn
        .query_row(
            "SELECT future_setting FROM providers WHERE id = 'test_prov_fut'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(restored_val, "custom_value_42");

    // Verify allowlisted extra table was restored
    let ref_note: String = dst_conn
        .query_row(
            "SELECT note FROM analytics_pricing_references WHERE route_provider_id = 'prov_route' AND route_model_id = 'ref-model-1'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(ref_note, "test ref");
}

/// VULN (audit, fix/security-audit): `restore_extra_tables` ignored
/// TABLE_BLACKLIST (it only guarded exports), so a crafted bundle could
/// INSERT OR REPLACE rows into operational tables that are explicitly
/// excluded from backups (cooldowns, usage, oauth device tickets, ...).
#[test]
fn test_restore_rejects_blacklisted_extra_tables() {
    let master_key = MasterKey::generate().unwrap();
    let mut dst_conn = setup_test_db();

    let bundle = BackupBundle {
        version: BACKUP_FORMAT_VERSION,
        exported_at: chrono::Utc::now().to_rfc3339(),
        openproxy_version: "1.0.0".into(),
        encrypted: false,
        kdf: None,
        kdf_salt: None,
        kdf_iterations: None,
        nonce: None,
        ciphertext: None,
        payload: Some(BackupPayload {
            extra_tables: BTreeMap::from([(
                "target_cooldowns".to_string(),
                vec![serde_json::json!({
                    "combo_target_id": 424242,
                    "cooldown_until": "2099-01-01T00:00:00Z",
                    "reason": "injected-by-bundle",
                    "failure_count": 9,
                })],
            )]),
            ..Default::default()
        }),
    };

    restore_backup(
        &mut dst_conn,
        &master_key,
        &bundle,
        &RestoreOptions::default(),
        None,
    )
    .unwrap();

    let injected: i64 = dst_conn
        .query_row(
            "SELECT COUNT(*) FROM target_cooldowns WHERE combo_target_id = 424242",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        injected, 0,
        "a blacklisted table must never be restored from a bundle"
    );
}

/// VULN (audit, fix/security-audit): the restore accepted a bundle
/// declaring a FUTURE format version (BACKUP_FORMAT_VERSION + 1) and
/// silently ignored the fields it did not know, restoring a
/// semantically-truncated state instead of failing closed.
#[test]
fn test_restore_rejects_future_format_version() {
    let master_key = MasterKey::generate().unwrap();
    let mut dst_conn = setup_test_db();

    let bundle = BackupBundle {
        version: BACKUP_FORMAT_VERSION + 1,
        exported_at: chrono::Utc::now().to_rfc3339(),
        openproxy_version: "1.0.0".into(),
        encrypted: false,
        kdf: None,
        kdf_salt: None,
        kdf_iterations: None,
        nonce: None,
        ciphertext: None,
        payload: Some(BackupPayload::default()),
    };

    let err = restore_backup(
        &mut dst_conn,
        &master_key,
        &bundle,
        &RestoreOptions::default(),
        None,
    );
    assert!(
        err.is_err(),
        "a future format version must fail closed, got {err:?}"
    );
}

#[test]
fn test_backup_restore_preserves_api_key_zdr() {
    let master_key = MasterKey::generate().unwrap();
    let src_conn = setup_test_db();

    src_conn
        .execute(
            "INSERT INTO api_keys (id, key_hash, key_prefix, label, scopes_json, is_active, zdr) \
             VALUES (1, 'hash_zdr_off', 'op_live_off', 'Standard Key', '[\"chat\"]', 1, 0), \
                    (2, 'hash_zdr_on', 'op_live_on_', 'ZDR Key', '[\"chat\"]', 1, 1)",
            [],
        )
        .unwrap();

    let bundle = export_backup(&src_conn, &master_key, None, true).unwrap();
    let payload = bundle.payload.as_ref().unwrap();
    assert_eq!(payload.api_keys.len(), 2);
    assert!(!payload.api_keys[0].zdr);
    assert!(payload.api_keys[1].zdr);
    assert!(
        !payload.api_keys[1].extra_fields.contains_key("zdr"),
        "zdr must be exported as a first-class BackupApiKey field, not in extra_fields"
    );

    let target_master_key = MasterKey::generate().unwrap();
    let mut dst_conn = setup_test_db();
    let report = restore_backup(
        &mut dst_conn,
        &target_master_key,
        &bundle,
        &RestoreOptions::default(),
        None,
    )
    .unwrap();
    assert!(report.success);
    assert_eq!(report.api_keys_restored, 2);

    let k1 = crate::api_keys::get_by_id(&dst_conn, crate::ids::ApiKeyId(1))
        .unwrap()
        .expect("restored key 1");
    let k2 = crate::api_keys::get_by_id(&dst_conn, crate::ids::ApiKeyId(2))
        .unwrap()
        .expect("restored key 2");
    assert!(!k1.zdr);
    assert!(k2.zdr);
}

#[test]
fn test_restore_migrates_legacy_read_scope_to_analytics() {
    let master_key = MasterKey::generate().unwrap();
    let mut dst_conn = setup_test_db();

    let bundle = BackupBundle {
        version: BACKUP_FORMAT_VERSION,
        exported_at: chrono::Utc::now().to_rfc3339(),
        openproxy_version: "1.0.0".into(),
        encrypted: false,
        kdf: None,
        kdf_salt: None,
        kdf_iterations: None,
        nonce: None,
        ciphertext: None,
        payload: Some(BackupPayload {
            api_keys: vec![
                BackupApiKey {
                    id: 1,
                    key_hash: "hash_legacy_read_chat".into(),
                    key_prefix: Some("op_live_rc_".into()),
                    label: Some("Legacy Read+Chat".into()),
                    scopes_json: r#"["read","chat"]"#.into(),
                    allowed_models_json: None,
                    allowed_combos_json: None,
                    is_active: true,
                    revoked_at: None,
                    expires_at: None,
                    created_by: None,
                    blacklisted_providers_json: None,
                    allowed_providers_json: None,
                    blacklisted_models_json: None,
                    only_whitelisted: false,
                    zdr: false,
                    extra_fields: BTreeMap::new(),
                },
                BackupApiKey {
                    id: 2,
                    key_hash: "hash_legacy_analytics_read".into(),
                    key_prefix: Some("op_live_ar_".into()),
                    label: Some("Legacy Analytics+Read".into()),
                    scopes_json: r#"["analytics","read"]"#.into(),
                    allowed_models_json: None,
                    allowed_combos_json: None,
                    is_active: true,
                    revoked_at: None,
                    expires_at: None,
                    created_by: None,
                    blacklisted_providers_json: None,
                    allowed_providers_json: None,
                    blacklisted_models_json: None,
                    only_whitelisted: false,
                    zdr: false,
                    extra_fields: BTreeMap::new(),
                },
            ],
            ..Default::default()
        }),
    };

    let report = restore_backup(
        &mut dst_conn,
        &master_key,
        &bundle,
        &RestoreOptions::default(),
        None,
    )
    .unwrap();
    assert!(report.success);
    assert_eq!(report.api_keys_restored, 2);

    let scopes_1: String = dst_conn
        .query_row("SELECT scopes_json FROM api_keys WHERE id = 1", [], |r| {
            r.get(0)
        })
        .unwrap();
    let scopes_2: String = dst_conn
        .query_row("SELECT scopes_json FROM api_keys WHERE id = 2", [], |r| {
            r.get(0)
        })
        .unwrap();

    assert_eq!(scopes_1, r#"["analytics","chat"]"#);
    assert_eq!(scopes_2, r#"["analytics"]"#);
}
