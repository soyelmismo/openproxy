//! Restore state and configuration from a backup bundle into SQLite.

use super::crypto::decrypt_bundle_payload;
use openproxy_db::MasterKey;
use openproxy_db::error::{map_db_error, map_db_error_ctx};
use openproxy_types::backup::{BACKUP_FORMAT_VERSION, BackupBundle, RestoreOptions, RestoreReport};
use openproxy_types::{CoreError, Result};
use rusqlite::{Connection, params};
use std::path::Path;

pub fn restore_backup(
    conn: &mut Connection,
    master_key: &MasterKey,
    bundle: &BackupBundle,
    options: &RestoreOptions,
    db_path: Option<&Path>,
) -> Result<RestoreReport> {
    let payload = preflight_bundle(bundle, options.passphrase.as_deref())?;
    restore_payload(conn, master_key, &payload, db_path)
}

/// Validate the bundle version and decrypt the payload WITHOUT touching the
/// database.
///
/// ROOT FIX (security audit): split out of `restore_backup` so the caller
/// (the admin handler) can run the whole version check + KDF + AES-GCM
/// decrypt BEFORE acquiring the pool's single SQLite writer. Before, a
/// bundle with a huge `kdf_iterations` pinned the writer — and with it every
/// usage write, cooldown and billing update — for the whole KDF duration.
pub fn preflight_bundle(
    bundle: &BackupBundle,
    passphrase: Option<&str>,
) -> Result<openproxy_types::backup::BackupPayload> {
    // ROOT FIX (security audit): fail closed on future formats. A bundle
    // from a newer OpenProxy may carry fields this code does not know; the
    // previous `+ 1` allowance silently dropped them and restored a
    // semantically truncated state instead of refusing.
    if bundle.version == 0 || bundle.version > BACKUP_FORMAT_VERSION {
        return Err(CoreError::Validation(format!(
            "Unsupported backup format version: {}. Expected <= {}",
            bundle.version, BACKUP_FORMAT_VERSION
        )));
    }

    decrypt_bundle_payload(bundle, passphrase)
}

/// Apply an already-decrypted payload to the database. The safety backup,
/// migrations and the transactional table swap all happen here, under the
/// caller's connection.
///
/// The bundle and the restore options were consumed by
/// [`preflight_bundle`] (version gate, KDF, AES-GCM decrypt) before the
/// caller took the DB writer; they are intentionally NOT parameters here so
/// no future caller can reintroduce the writer-pinning window.
pub fn restore_payload(
    conn: &mut Connection,
    master_key: &MasterKey,
    payload: &openproxy_types::backup::BackupPayload,
    db_path: Option<&Path>,
) -> Result<RestoreReport> {
    // 1. Safety backup before making any changes
    let mut safety_backup_path = None;
    if let Some(path) = db_path
        && path.exists()
    {
        let _ = openproxy_db::maintenance::checkpoint_wal(conn);
        let timestamp = chrono::Utc::now().format("%Y%m%d_%H%M%S");
        let dest_str = format!("{}.safety-backup-{}.db", path.display(), timestamp);
        let dest = Path::new(&dest_str);
        if let Ok(()) = std::fs::copy(path, dest).map(|_| ()) {
            // ROOT FIX (audit A6-03): the safety backup is a full copy of
            // the payment database — it must not stay world-readable just
            // because fs::copy inherited the source mode (or the umask).
            // Tighten to owner-only, same rule as the live DB file.
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if let Ok(meta) = std::fs::metadata(dest) {
                    let mut perms = meta.permissions();
                    perms.set_mode(perms.mode() & 0o600);
                    let _ = std::fs::set_permissions(dest, perms);
                }
            }
            safety_backup_path = Some(dest_str);
        }
    }

    // 2. Ensure target database schema is at latest version
    openproxy_db::migrations::run(conn)?;

    // 3. Run restore in an immediate transaction with FK checks, ensuring
    // `PRAGMA foreign_keys = ON` is restored even on early error return.
    conn.execute_batch("PRAGMA foreign_keys = OFF;")
        .map_err(|e| map_db_error_ctx("disable foreign keys")(e))?;

    let res = (|| -> Result<RestoreReport> {
        let tx = conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .map_err(|e| map_db_error_ctx("begin restore transaction")(e))?;

        // Clear dependent and existing tables. `api_key_quotas` is only present
        // when its migration ran (payments-era schema); a restore into a
        // minimal-schema target must skip it instead of failing the batch.
        let has_api_key_quotas: bool = tx
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'api_key_quotas'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .map(|n| n > 0)
        .map_err(|e| map_db_error_ctx("probe api_key_quotas table")(e))?;
        let mut clean_sql = String::from(
            "DELETE FROM target_cooldowns; \
         DELETE FROM provider_proxy_cooldowns; \
         DELETE FROM provider_favicons; \
         DELETE FROM live_limited_models; \
         DELETE FROM oauth_device_tickets; \
         UPDATE usage SET api_key_id = NULL; \
         DELETE FROM combo_targets; \
         DELETE FROM combos; \
         DELETE FROM accounts; \
         DELETE FROM models; \
         DELETE FROM providers; \
         DELETE FROM proxy_sources; \
         DELETE FROM api_keys; \
         DELETE FROM app_config; \
         DELETE FROM sqlite_sequence WHERE name IN ('combo_targets', 'combos', 'accounts', 'models', 'api_keys');",
        );
        if has_api_key_quotas {
            clean_sql.insert_str(0, "DELETE FROM api_key_quotas; ");
        }
        tx.execute_batch(&clean_sql)
            .map_err(|e| map_db_error_ctx("clean tables for restore")(e))?;

        // Restore providers
        let provider_cols: std::collections::HashSet<String> =
            crate::backup::introspection::get_table_columns(&tx, "providers")
                .unwrap_or_default()
                .into_iter()
                .collect();

        let mut stmt = tx
        .prepare(
            "INSERT INTO providers ( \
                id, name, base_url, auth_type, format, extra_headers_json, \
                auto_activate_keyword, active, use_proxies, current_proxy_id, \
                proxy_rotation_errors, rate_limit_scope, notif_keyword_only, \
                proxy_rotation_mode, direct_first, stream_mode, prune_models, prompt_cache_ttl \
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)",
        )
        .map_err(map_db_error)?;

        let mut providers_restored = 0;
        for p in &payload.providers {
            let safe_proxy_id = existing_proxy_id(&tx, p.current_proxy_id.as_deref());

            stmt.execute(params![
                p.id.as_str(),
                p.name,
                p.base_url,
                p.auth_type.as_str(),
                p.format.as_str(),
                p.extra_headers_json,
                p.auto_activate_keyword,
                p.active as i64,
                p.use_proxies as i64,
                safe_proxy_id,
                p.proxy_rotation_errors,
                p.rate_limit_scope.as_str(),
                p.notif_keyword_only as i64,
                p.proxy_rotation_mode,
                p.direct_first as i64,
                p.stream_mode,
                p.prune_models as i64,
                p.prompt_cache_ttl,
            ])
            .map_err(|e| map_db_error_ctx(format!("restore provider {}", p.id))(e))?;

            if !p.extra_fields.is_empty() {
                let _ = crate::backup::introspection::restore_extra_columns(
                    &tx,
                    "providers",
                    "id",
                    &rusqlite::types::ToSqlOutput::from(p.id.as_str()),
                    &p.extra_fields,
                    &provider_cols,
                );
            }

            providers_restored += 1;
        }
        drop(stmt);

        // Ensure virtual combo provider exists
        tx.execute(
        "INSERT OR IGNORE INTO providers (id, name, base_url, auth_type, format, rate_limit_scope) \
         VALUES ('combo', 'Virtual Combo Provider', 'http://virtual.combo', 'bearer', 'openai', 'account')",
        [],
    )
    .map_err(|e| map_db_error_ctx("seed virtual combo provider")(e))?;

        // Restore accounts with re-encryption using local MasterKey
        let account_cols: std::collections::HashSet<String> =
            crate::backup::introspection::get_table_columns(&tx, "accounts")
                .unwrap_or_default()
                .into_iter()
                .collect();

        let mut stmt = tx
            .prepare(
                "INSERT INTO accounts ( \
                id, provider_id, api_key_encrypted, label, priority, \
                extra_config_json, health_status, rate_limited_until, auth_type, \
                email, oauth_scope, oauth_provider_specific, expires_at, \
                access_token_encrypted, refresh_token_encrypted, current_proxy_id \
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
            )
            .map_err(map_db_error)?;

        let mut accounts_restored = 0;
        for a in &payload.accounts {
            let api_key_raw = a.api_key.as_deref().unwrap_or("");
            let api_key_enc = master_key.encrypt(api_key_raw)?;

            let access_token_enc = if let Some(token) = &a.access_token {
                Some(master_key.encrypt(token)?)
            } else {
                None
            };

            let refresh_token_enc = if let Some(token) = &a.refresh_token {
                Some(master_key.encrypt(token)?)
            } else {
                None
            };

            let oauth_specific_enc = if let Some(spec) = &a.oauth_provider_specific {
                Some(openproxy_db::accounts::encrypt_oauth_provider_specific(
                    spec, master_key,
                )?)
            } else {
                None
            };

            let safe_acc_proxy_id = existing_proxy_id(&tx, a.current_proxy_id.as_deref());

            stmt.execute(params![
                a.id,
                a.provider_id.as_str(),
                api_key_enc,
                a.label,
                a.priority,
                a.extra_config_json,
                a.health_status,
                a.rate_limited_until,
                a.auth_type,
                a.email,
                a.oauth_scope,
                oauth_specific_enc,
                a.expires_at,
                access_token_enc,
                refresh_token_enc,
                safe_acc_proxy_id,
            ])
            .map_err(|e| map_db_error_ctx(format!("restore account {}", a.id))(e))?;

            if !a.extra_fields.is_empty() {
                let _ = crate::backup::introspection::restore_extra_columns(
                    &tx,
                    "accounts",
                    "id",
                    &rusqlite::types::ToSqlOutput::from(a.id),
                    &a.extra_fields,
                    &account_cols,
                );
            }

            accounts_restored += 1;
        }
        drop(stmt);

        // Restore models
        let model_cols: std::collections::HashSet<String> =
            crate::backup::introspection::get_table_columns(&tx, "models")
                .unwrap_or_default()
                .into_iter()
                .collect();

        let mut stmt = tx
            .prepare(
                "INSERT INTO models ( \
                id, provider_id, model_id, display_name, target_format, \
                timeout_overrides_json, active, custom, context_length, \
                max_output_tokens, capabilities_json, family, model_type, \
                input_modalities_json, output_modalities_json, manually_disabled_at \
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
            )
            .map_err(map_db_error)?;

        let mut models_restored = 0;
        for m in &payload.models {
            stmt.execute(params![
                m.id,
                m.provider_id.as_str(),
                m.model_id.as_str(),
                m.display_name,
                m.target_format.as_str(),
                m.timeout_overrides_json,
                m.active as i64,
                m.custom as i64,
                m.context_length,
                m.max_output_tokens,
                m.capabilities_json,
                m.family,
                m.model_type,
                m.input_modalities_json,
                m.output_modalities_json,
                m.manually_disabled_at,
            ])
            .map_err(|e| map_db_error_ctx(format!("restore model {}", m.model_id))(e))?;

            if !m.extra_fields.is_empty() {
                let _ = crate::backup::introspection::restore_extra_columns(
                    &tx,
                    "models",
                    "id",
                    &rusqlite::types::ToSqlOutput::from(m.id),
                    &m.extra_fields,
                    &model_cols,
                );
            }

            models_restored += 1;
        }
        drop(stmt);

        // Restore combos
        let combo_cols: std::collections::HashSet<String> =
            crate::backup::introspection::get_table_columns(&tx, "combos")
                .unwrap_or_default()
                .into_iter()
                .collect();

        let mut stmt = tx
            .prepare(
                "INSERT INTO combos ( \
                id, name, strategy, race_size, preventive_rate_limit, \
                context_window, priority_mode, cooldown_mode, cooldown_base_secs, \
                cooldown_max_secs, cooldown_factor, lkgp_exploration_rate, \
                selection_window_secs, decision_model, decision_timeout_ms, max_output_tokens \
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
            )
            .map_err(map_db_error)?;

        let mut combos_restored = 0;
        for c in &payload.combos {
            stmt.execute(params![
                c.id,
                c.name,
                c.strategy.as_str(),
                c.race_size,
                c.preventive_rate_limit as i64,
                c.context_window,
                c.priority_mode.as_str(),
                c.cooldown_mode.as_str(),
                c.cooldown_base_secs.map(|v| v as i64),
                c.cooldown_max_secs.map(|v| v as i64),
                c.cooldown_factor,
                c.lkgp_exploration_rate,
                c.selection_window_secs.map(|v| v as i64),
                c.decision_model,
                c.decision_timeout_ms.map(|v| v as i64),
                c.max_output_tokens,
            ])
            .map_err(|e| map_db_error_ctx(format!("restore combo {}", c.name))(e))?;

            if !c.extra_fields.is_empty() {
                let _ = crate::backup::introspection::restore_extra_columns(
                    &tx,
                    "combos",
                    "id",
                    &rusqlite::types::ToSqlOutput::from(c.id),
                    &c.extra_fields,
                    &combo_cols,
                );
            }

            combos_restored += 1;
        }
        drop(stmt);

        // Restore combo targets
        let target_cols: std::collections::HashSet<String> =
            crate::backup::introspection::get_table_columns(&tx, "combo_targets")
                .unwrap_or_default()
                .into_iter()
                .collect();

        let mut stmt = tx
            .prepare(
                "INSERT INTO combo_targets ( \
                id, combo_id, provider_id, account_id, model_row_id, \
                sub_combo_id, upstream_model_id, priority_order, weight, \
                active, cooldown_mode, cooldown_base_secs, \
                cooldown_max_secs, cooldown_factor, thinking_effort, description, \
                selected_accounts \
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
            )
            .map_err(map_db_error)?;

        let valid_account_ids: std::collections::HashSet<i64> =
            payload.accounts.iter().map(|a| a.id).collect();
        let valid_model_ids: std::collections::HashSet<i64> =
            payload.models.iter().map(|m| m.id).collect();
        let valid_combo_ids: std::collections::HashSet<i64> =
            payload.combos.iter().map(|c| c.id).collect();

        let mut combo_targets_restored = 0;
        for t in &payload.combo_targets {
            let safe_account_id = t.account_id.filter(|id| valid_account_ids.contains(id));
            let safe_model_row_id = t.model_row_id.filter(|id| valid_model_ids.contains(id));
            let safe_sub_combo_id = t.sub_combo_id.filter(|id| valid_combo_ids.contains(id));

            stmt.execute(params![
                t.id,
                t.combo_id,
                t.provider_id.as_str(),
                safe_account_id,
                safe_model_row_id,
                safe_sub_combo_id,
                t.upstream_model_id,
                t.priority_order,
                t.weight,
                t.active as i64,
                t.cooldown_mode.as_ref().map(|m| m.as_str()),
                t.cooldown_base_secs.map(|v| v as i64),
                t.cooldown_max_secs.map(|v| v as i64),
                t.cooldown_factor,
                t.thinking_effort,
                t.description,
                t.selected_accounts,
            ])
            .map_err(|e| map_db_error_ctx(format!("restore combo target {}", t.id))(e))?;

            if !t.extra_fields.is_empty() {
                let _ = crate::backup::introspection::restore_extra_columns(
                    &tx,
                    "combo_targets",
                    "id",
                    &rusqlite::types::ToSqlOutput::from(t.id),
                    &t.extra_fields,
                    &target_cols,
                );
            }

            combo_targets_restored += 1;
        }
        drop(stmt);

        // Restore proxy sources
        let proxy_source_cols: std::collections::HashSet<String> =
            crate::backup::introspection::get_table_columns(&tx, "proxy_sources")
                .unwrap_or_default()
                .into_iter()
                .collect();

        let mut stmt = tx
            .prepare(
                "INSERT INTO proxy_sources (id, name, url, priority, active, is_builtin) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )
            .map_err(map_db_error)?;

        let mut proxy_sources_restored = 0;
        for ps in &payload.proxy_sources {
            stmt.execute(params![
                ps.id,
                ps.name,
                ps.url,
                ps.priority,
                ps.active as i64,
                ps.is_builtin as i64,
            ])
            .map_err(|e| map_db_error_ctx(format!("restore proxy source {}", ps.name))(e))?;

            if !ps.extra_fields.is_empty() {
                let _ = crate::backup::introspection::restore_extra_columns(
                    &tx,
                    "proxy_sources",
                    "id",
                    &rusqlite::types::ToSqlOutput::from(ps.id.as_str()),
                    &ps.extra_fields,
                    &proxy_source_cols,
                );
            }

            proxy_sources_restored += 1;
        }
        drop(stmt);

        // Restore API keys
        let api_key_cols: std::collections::HashSet<String> =
            crate::backup::introspection::get_table_columns(&tx, "api_keys")
                .unwrap_or_default()
                .into_iter()
                .collect();

        let mut stmt = tx
            .prepare(
                "INSERT INTO api_keys ( \
                id, key_hash, key_prefix, label, scopes_json, \
                allowed_models_json, allowed_combos_json, is_active, revoked_at, \
                expires_at, created_by, blacklisted_providers_json, \
                blacklisted_models_json, only_whitelisted, allowed_providers_json \
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15)",
            )
            .map_err(map_db_error)?;

        let mut api_keys_restored = 0;
        for k in &payload.api_keys {
            stmt.execute(params![
                k.id,
                k.key_hash,
                k.key_prefix,
                k.label,
                k.scopes_json,
                k.allowed_models_json,
                k.allowed_combos_json,
                k.is_active as i64,
                k.revoked_at,
                k.expires_at,
                k.created_by,
                k.blacklisted_providers_json,
                k.blacklisted_models_json,
                k.only_whitelisted as i64,
                k.allowed_providers_json,
            ])
            .map_err(|e| map_db_error_ctx(format!("restore api key {}", k.id))(e))?;

            if !k.extra_fields.is_empty() {
                let _ = crate::backup::introspection::restore_extra_columns(
                    &tx,
                    "api_keys",
                    "id",
                    &rusqlite::types::ToSqlOutput::from(k.id),
                    &k.extra_fields,
                    &api_key_cols,
                );
            }

            api_keys_restored += 1;
        }
        drop(stmt);

        // Restore app_config
        let mut stmt = tx
        .prepare(
            "INSERT INTO app_config (key, value, updated_at) VALUES (?1, ?2, ?3) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
        )
        .map_err(map_db_error)?;

        let mut app_config_restored = 0;
        for cfg in &payload.app_config {
            stmt.execute(params![cfg.key, cfg.value, cfg.updated_at])
                .map_err(|e| map_db_error_ctx(format!("restore app_config {}", cfg.key))(e))?;
            app_config_restored += 1;
        }
        drop(stmt);

        // Restore extra unmapped tables (if any)
        crate::backup::introspection::restore_extra_tables(&tx, &payload.extra_tables)?;
        // Dangling-reference cleanup assumes the payments-era schema (tier_id
        // column, credit_tiers and api_key_quotas). Restoring into a
        // minimal-schema target skips them instead of failing the batch.
        let api_key_cols: std::collections::HashSet<String> =
            crate::backup::introspection::get_table_columns(&tx, "api_keys")
                .unwrap_or_default()
                .into_iter()
                .collect();
        let table_exists = |name: &str| -> openproxy_types::Result<bool> {
            tx.query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
                params![name],
                |r| r.get::<_, i64>(0),
            )
            .map(|n| n > 0)
            .map_err(|e| map_db_error_ctx(format!("probe {name} table"))(e))
        };
        let has_tier_id = api_key_cols.contains("tier_id") && table_exists("credit_tiers")?;
        let has_quotas = table_exists("api_key_quotas")?;
        let mut dangling_sql = String::new();
        if has_tier_id {
            dangling_sql.push_str(
                "UPDATE api_keys SET tier_id = NULL WHERE tier_id IS NOT NULL \
             AND tier_id NOT IN (SELECT id FROM credit_tiers); ",
            );
        }
        if has_quotas {
            dangling_sql.push_str(
                "DELETE FROM api_key_quotas WHERE api_key_id NOT IN (SELECT id FROM api_keys); ",
            );
        }
        if !dangling_sql.is_empty() {
            tx.execute_batch(&dangling_sql).map_err(|e| {
                map_db_error_ctx("clean dangling tier/quota references after restore")(e)
            })?;
        }

        // Verify foreign keys
        let mut fk_stmt = tx
            .prepare("PRAGMA foreign_key_check;")
            .map_err(|e| map_db_error_ctx("prepare foreign_key_check")(e))?;

        let fk_violations = fk_stmt
            .query_map([], |row| {
                let table: String = row.get(0)?;
                let rowid: i64 = row.get(1)?;
                let target_table: String = row.get(2)?;
                let fkid: i64 = row.get(3)?;
                Ok(format!(
                    "{table} (rowid {rowid}) references invalid {target_table} (fkid {fkid})"
                ))
            })
            .map_err(|e| map_db_error_ctx("query foreign_key_check")(e))?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|e| map_db_error_ctx("collect foreign_key_check")(e))?;

        if !fk_violations.is_empty() {
            return Err(CoreError::Validation(format!(
                "Foreign key constraints failed during restore: {}",
                fk_violations.join(", ")
            )));
        }
        drop(fk_stmt);

        // Commit transaction
        tx.commit()
            .map_err(|e| map_db_error_ctx("commit restore transaction")(e))?;

        Ok(RestoreReport {
            success: true,
            safety_backup_path,
            providers_restored,
            accounts_restored,
            models_restored,
            combos_restored,
            combo_targets_restored,
            proxy_sources_restored,
            api_keys_restored,
            app_config_restored,
            migrations_applied: 0,
            message: format!(
                "Restore successful: restored {providers_restored} providers, {accounts_restored} accounts, {models_restored} models, {combos_restored} combos."
            ),
        })
    })();
    let _ = conn.execute_batch("PRAGMA foreign_keys = ON;");
    res
}

fn existing_proxy_id<'a>(conn: &Connection, proxy_id: Option<&'a str>) -> Option<&'a str> {
    proxy_id.filter(|pid| {
        conn.query_row("SELECT 1 FROM free_proxies WHERE id = ?1", [pid], |_| {
            Ok(true)
        })
        .unwrap_or(false)
    })
}

#[cfg(test)]
mod proxy_tests;
