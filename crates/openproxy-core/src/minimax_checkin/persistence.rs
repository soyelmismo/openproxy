//! DB state loading, metadata persistence, and display helpers for MiniMax check-in.

use std::sync::Arc;

use crate::accounts;
use crate::error::{CoreError, Result};
use crate::ids::AccountId;
use crate::oauth::minimax::MiniMaxAccountMeta;
use crate::oauth::minimax::checkin::DailyCheckinSummary;
use crate::oauth::minimax::identity::MiniMaxIdentity;
use crate::oauth::minimax::matrix::MiniMaxRegion;
use openproxy_db::DbPool;
use openproxy_db::secrets::MasterKey;

pub(super) struct LoadedAccountState {
    pub(super) provider_id: String,
    pub(super) label: Option<String>,
    pub(super) access_token: Option<String>,
    pub(super) refresh_token: Option<String>,
    pub(super) expires_at: Option<String>,
    pub(super) meta: MiniMaxAccountMeta,
}

pub(crate) struct PersistCheckinInput<'a> {
    pub(crate) meta: &'a MiniMaxAccountMeta,
    pub(crate) summary: Option<&'a DailyCheckinSummary>,
    pub(crate) checkin_date: &'a str,
    pub(crate) final_email: Option<&'a str>,
    pub(crate) final_label: &'a str,
}

pub(super) async fn load_account_state(
    db_pool: &Arc<DbPool>,
    master_key: &Arc<MasterKey>,
    account_id: AccountId,
) -> Result<LoadedAccountState> {
    let pool = Arc::clone(db_pool);
    let key = Arc::clone(master_key);
    tokio::task::spawn_blocking(move || -> Result<LoadedAccountState> {
        let conn = pool.reader();
        let account = accounts::get(&conn, account_id, &key)?
            .ok_or(CoreError::AccountNotFound(account_id.0))?;
        let access_token = accounts::decrypt_access_token(&conn, account_id, &key).ok();
        let refresh_token = accounts::decrypt_refresh_token(&conn, account_id, &key)
            .ok()
            .flatten();
        let meta = openproxy_db::accounts::read_provider_meta::<MiniMaxAccountMeta>(
            &conn,
            Some(&key),
            account_id.0,
        )?
        .unwrap_or_default();

        Ok(LoadedAccountState {
            provider_id: account.provider_id.0,
            label: account.label.map(|b| b.to_string()),
            access_token,
            refresh_token,
            expires_at: account.expires_at.map(|b| b.to_string()),
            meta,
        })
    })
    .await
    .map_err(|e| CoreError::Internal(format!("spawn failed: {e}")))?
}

pub(super) fn default_region_for_provider(provider_id: &str) -> MiniMaxRegion {
    if provider_id.eq_ignore_ascii_case("minimax-cn") {
        MiniMaxRegion::China
    } else {
        MiniMaxRegion::Global
    }
}

pub(super) fn user_id_from_jwt(access_token: &str) -> Option<String> {
    openproxy_adapters::jwt::payload_json(access_token).and_then(|claims| {
        claims
            .get("sub")
            .or_else(|| claims.get("account_id"))
            .or_else(|| claims.get("user_id"))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
    })
}

/// Derives the best non-empty account display label, prioritizing email, then a
/// non-generic display name, then `MiniMax User {user_id}`.
pub fn resolve_display_label(
    email: Option<&str>,
    identity: &MiniMaxIdentity,
    user_id: &str,
) -> String {
    if let Some(em) = email.map(str::trim).filter(|s| !s.is_empty()) {
        return em.to_string();
    }
    if let Some(name) = identity
        .display_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("MiniMax User"))
    {
        return name.to_string();
    }
    format!("MiniMax User {user_id}")
}

/// Persists MiniMax check-in and identity/membership fields atomically inside an
/// `unchecked_transaction()`, merging into the existing `oauth_provider_specific`
/// JSON map so OAuth credentials and unrelated keys are preserved.
pub(crate) fn persist_minimax_checkin(
    db_pool: &DbPool,
    master_key: &MasterKey,
    account_id: AccountId,
    input: &PersistCheckinInput<'_>,
) -> Result<()> {
    let conn = db_pool
        .try_writer_for(openproxy_db::conn::ADMIN_LOCK_TIMEOUT)
        .ok_or_else(|| CoreError::Internal("writer timeout".into()))?;
    let tx = conn
        .unchecked_transaction()
        .map_err(openproxy_db::error::map_db_error)?;

    let row: Option<String> = tx
        .query_row(
            "SELECT oauth_provider_specific FROM accounts WHERE id = ?1",
            rusqlite::params![account_id.0],
            |r| r.get(0),
        )
        .ok()
        .flatten();

    let mut map = match row.as_deref().filter(|s| !s.trim().is_empty()) {
        Some(raw_enc) => {
            let plain =
                openproxy_db::accounts::decrypt_oauth_provider_specific(Some(raw_enc), master_key);
            match plain.as_deref().and_then(|p| {
                serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(p).ok()
            }) {
                Some(existing) => existing,
                None => {
                    tracing::error!(
                        account_id = account_id.0,
                        "minimax check-in metadata not persisted: existing oauth_provider_specific is unreadable"
                    );
                    return Ok(());
                }
            }
        }
        None => serde_json::Map::new(),
    };

    if let Some(ref uid) = input.meta.real_user_id {
        map.insert(
            "real_user_id".to_string(),
            serde_json::Value::String(uid.clone()),
        );
    }
    if let Some(ref em) = input.meta.email {
        map.insert("email".to_string(), serde_json::Value::String(em.clone()));
    }
    if let Some(ref gid) = input.meta.op_group_id {
        map.insert(
            "op_group_id".to_string(),
            serde_json::Value::String(gid.clone()),
        );
    }
    if let Some(ref tier) = input.meta.token_plan_tier {
        map.insert(
            "token_plan_tier".to_string(),
            serde_json::Value::String(tier.clone()),
        );
    }
    if let Some(ref credits) = input.meta.credit_balance {
        map.insert(
            "credit_balance".to_string(),
            serde_json::Value::String(credits.clone()),
        );
    }
    if let Some(sum) = input.summary {
        map.insert(
            "streak_days".to_string(),
            serde_json::Value::Number(sum.streak_days.into()),
        );
        if sum.claimed_today {
            map.insert(
                "last_checkin_date".to_string(),
                serde_json::Value::String(input.checkin_date.to_string()),
            );
        }
    }

    let updated_json = serde_json::to_string(&map).map_err(|e| CoreError::Parse(e.to_string()))?;
    let encrypted_meta =
        openproxy_db::accounts::encrypt_oauth_provider_specific(&updated_json, master_key)?;
    tx.execute(
        "UPDATE accounts SET oauth_provider_specific = ?1, email = COALESCE(?2, email), \
         label = COALESCE(NULLIF(label, ''), ?3) WHERE id = ?4",
        rusqlite::params![
            encrypted_meta,
            input.final_email,
            input.final_label,
            account_id.0
        ],
    )
    .map_err(openproxy_db::error::map_db_error_ctx(
        "update minimax provider_specific + label",
    ))?;
    tx.commit().map_err(openproxy_db::error::map_db_error)?;
    Ok(())
}
