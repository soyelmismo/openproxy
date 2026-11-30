//! Notifications tray: surfaces discovery + system events to dashboard users.
//!
//! ## Design
//!
//! - **Persistence**: `notifications` table (migration 000036). Rows are never
//!   updated except for `read_at`/`archived_at`.
//! - **Push**: process-global `broadcast::Sender<Arc<NotificationEvent>>` (capacity
//!   [`BROADCAST_CAPACITY`]). The WS handler subscribes and pushes to clients.
//! - **Generation**: rows commit atomically with the model changes they
//!   describe (inside `upsert_many` / `apply_auto_activation`), so the
//!   broadcast happens after the transaction commits.
//! - **De-duplication**: the `idx_notifications_dedup` unique index on
//!   `(kind, dedup_key, date(created_at))` collapses duplicates within 24h via
//!   `INSERT OR IGNORE`.
//!
//! Adding a kind: append a migration extending the CHECK constraint, add the
//! `KIND_*` const and its `Serialize` payload, add a `record_*` helper, and
//! handle the kind in the notifications view.

#![cfg_attr(test, allow(clippy::unwrap_used, clippy::expect_used))]

use anyhow::Result;
use rusqlite::{Connection, OptionalExtension as _, params};
use serde::{Deserialize, Serialize};

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use tokio::sync::broadcast;

pub const KIND_MODEL_NEW: &str = "model_new";
pub const KIND_MODEL_GONE: &str = "model_gone";
pub const KIND_MODEL_AUTO_ACTIVATED: &str = "model_auto_activated";
pub const KIND_SYSTEM: &str = "system";

pub const BROADCAST_CAPACITY: usize = 64;

// System notification codes. `code` is the stable machine-readable identifier
// the frontend maps to an icon/color/body template, and it also selects the
// dedup semantics: `record_system` dedupes by `code` alone (one row per code
// per 24h, for provider-wide events), while per-entity events pass a
// `dedup_key` like `circuit_open:{account_id}` to `insert_and_broadcast` so
// each entity gets its own row and one entity flapping within 24h collapses.

/// Discovery tick failed for a provider (network down, upstream 5xx,
/// bad key). Emitted by `discovery_scheduler`. Dedup: per-code (one
/// row per 24h per provider, via `record_system`).
pub const CODE_DISCOVERY_FAILED: &str = "discovery_failed";

/// An account's API key failed to decrypt (wrong master key, corrupt
/// ciphertext). Emitted by `discovery_scheduler`. Dedup: per-code.
pub const CODE_ACCOUNT_KEY_DECRYPT_FAILED: &str = "account_key_decrypt_failed";

/// A per-account circuit breaker transitioned from closed (Healthy) to
/// open (Unhealthy) after the failure threshold was reached. Emitted
/// by the pipeline's `execute_single` post-dispatch path. Dedup:
/// per-account (`circuit_open:{account_id}`).
pub const CODE_CIRCUIT_OPEN: &str = "circuit_open";

/// An OAuth token refresh failed repeatedly, or an OAuth-protected
/// request returned 401 and the token couldn't be refreshed. Emitted
/// by `oauth::start_refresh_scheduler` and the pipeline's proactive
/// refresh path. Dedup: per-account (`oauth_expired:{account_id}`).
pub const CODE_OAUTH_EXPIRED: &str = "oauth_expired";

/// An account's API key is being rejected by the upstream (401/403).
/// Emitted by the pipeline's `dispatch_upstream` 4xx detection path.
/// Dedup: per-account (`account_invalid:{account_id}`).
pub const CODE_ACCOUNT_INVALID: &str = "account_invalid";

/// An account's remaining quota is below the low-water threshold
/// (default 10% of the limit). Emitted by the
/// `refresh_account_quota` admin handler after a successful fetch.
/// Dedup: per-account (`quota_low:{account_id}`).
pub const CODE_QUOTA_LOW: &str = "quota_low";

/// An account's quota fetch attempt failed.
/// Dedup: per-account (`quota_fetch_failed:{account_id}`).
pub const CODE_QUOTA_FETCH_FAILED: &str = "quota_fetch_failed";

/// A proxy assigned to a provider/account failed connection or was rotated.
/// Dedup: per-provider (`proxy_failed:{provider_id}`).
pub const CODE_PROXY_FAILED: &str = "proxy_failed";

/// Process-global broadcast channel for real-time push to WS clients.
/// Subscribed by `stream_usage_rows` in handlers/admin.rs (see F2).
pub static NOTIF_TX: OnceLock<broadcast::Sender<Arc<NotificationEvent>>> = OnceLock::new();

/// Process-global master switch. When `false` every insert path early-returns
/// without touching the DB or the broadcast channel. Hydrated at boot from the
/// `notifications_enabled` key in `app_config` and flipped at runtime by
/// `PUT /admin/api/config/notifications-enabled`.
static NOTIFICATIONS_ENABLED: AtomicBool =
    AtomicBool::new(openproxy_db::app_config::NOTIFICATIONS_ENABLED_DEFAULT);

/// Read the current global notifications flag.
pub fn is_enabled() -> bool {
    NOTIFICATIONS_ENABLED.load(Ordering::Relaxed)
}

/// Replace the live global notifications flag. Called by the admin
/// PUT endpoint after the DB UPSERT and by the boot hydration path.
pub fn set_enabled(enabled: bool) {
    NOTIFICATIONS_ENABLED.store(enabled, Ordering::Relaxed);
}

/// Initialize the broadcast channel. Called once at server startup from
/// state.rs. Idempotent — subsequent calls are no-ops and return the
/// already-installed sender.
pub fn init_broadcast() -> &'static broadcast::Sender<Arc<NotificationEvent>> {
    NOTIF_TX.get_or_init(|| {
        let (tx, _rx) = broadcast::channel(BROADCAST_CAPACITY);
        let tx_clone = broadcast::Sender::clone(&tx);
        let _ =
            openproxy_types::notifications::NOTIFICATION_PUBLISHER.set(Box::new(move |event| {
                if tx_clone.receiver_count() > 0 {
                    let _ = tx_clone.send(Arc::new(event));
                }
            }));
        tx
    })
}

/// Get the sender if initialized. Returns `None` if `init_broadcast` hasn't
/// been called yet (e.g. in tests that don't boot the full AppState).
pub fn try_get_tx() -> Option<&'static broadcast::Sender<Arc<NotificationEvent>>> {
    NOTIF_TX.get()
}

/// Subscribe to the process-global notification broadcast channel if initialized.
pub fn subscribe() -> Option<broadcast::Receiver<Arc<NotificationEvent>>> {
    try_get_tx().map(broadcast::Sender::subscribe)
}

pub use openproxy_types::NotificationEvent;

// Per-kind payload structs. These are the contract between Rust and the
// frontend: changes here belong in the TypeScript types too.

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModelNewPayload {
    pub provider_id: String,
    pub model_id: String,
    pub display_name: Option<String>,
    pub target_format: String,
    pub context_length: Option<i64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModelGonePayload {
    pub provider_id: String,
    pub model_id: String,
    /// The display_name the model had when it was deleted. `None` when it
    /// could not be read before the DELETE.
    pub display_name: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModelAutoActivatedPayload {
    pub provider_id: String,
    pub model_id: String,
    pub display_name: Option<String>,
    /// The keyword that matched (from `providers.auto_activate_keyword`).
    /// `None` means "provider had no keyword, all new models auto-activated".
    pub matched_keyword: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SystemPayload {
    /// Stable machine-readable code, e.g. `"discovery_failed"`,
    /// `"oauth_expired"`, `"circuit_opened"`. Frontend can use this for
    /// icon/color if desired.
    pub code: String,
    /// Human-readable message.
    pub message: String,
    /// Optional provider_id if the system event is provider-scoped.
    pub provider_id: Option<String>,
    /// Optional free-form details (e.g. the error string).
    pub details: Option<serde_json::Value>,
}

#[derive(Serialize)]
struct SystemPayloadRef<'a> {
    code: &'a str,
    message: &'a str,
    provider_id: Option<&'a str>,
    details: Option<&'a serde_json::Value>,
}

// DB operations, re-exported from openproxy-db.

pub use openproxy_db::notifications::{
    NotificationRow, RETENTION_DAYS, RETENTION_OFFSET, archive, archive_all, delete, insert,
    insert_many, list, mark_all_read, mark_read, prune, unread_count,
};

/// Same as [`insert`] but also broadcasts the event to WS clients if a new
/// row was inserted (or an existing dedup row was found). This is the
/// primary entry point from non-transactional code paths (e.g. system
/// notifications from the scheduler).
pub fn insert_and_broadcast(
    conn: &Connection,
    kind: &str,
    payload: &serde_json::Value,
    dedup_key: Option<&str>,
    provider_id: Option<&str>,
) -> Result<Option<i64>> {
    // Disabled: skip insert and broadcast. Callers treat `Ok(None)` as
    // "nothing emitted".
    if !is_enabled() {
        return Ok(None);
    }
    let id = insert(conn, kind, payload, dedup_key, provider_id)?;
    if let Some(id) = id {
        broadcast_one(conn, id, kind, payload)?;
    }
    Ok(id)
}

/// Broadcast an already-inserted notification to WS clients. Used when the
/// insert happened inside a transaction (e.g. `upsert_many`) and we can't
/// broadcast from within the tx (the row isn't visible to other connections
/// until commit). Called AFTER the transaction commits.
///
/// Early-returns before querying `created_at` or cloning `payload` when no
/// broadcast subscribers are connected.
pub fn broadcast_one(
    conn: &Connection,
    id: i64,
    kind: &str,
    payload: &serde_json::Value,
) -> Result<()> {
    // W1 global gate: nothing to broadcast when notifications are off.
    if !is_enabled() {
        return Ok(());
    }
    let Some(tx) = try_get_tx() else {
        return Ok(());
    };
    if tx.receiver_count() == 0 {
        return Ok(());
    }
    let created_at = openproxy_db::notifications::get_created_at(conn, id)?
        .unwrap_or_else(|| chrono::Utc::now().to_rfc3339());
    let _ = tx.send(Arc::new(NotificationEvent {
        id,
        kind: kind.to_string(),
        payload: payload.to_owned(),
        created_at,
    }));
    Ok(())
}

/// Broadcast a [`NotificationEvent`] directly to active subscribers.
/// No-ops immediately when the channel is uninitialized or has no receivers.
pub fn broadcast_event(event: NotificationEvent) {
    if let Some(tx) = try_get_tx()
        && tx.receiver_count() > 0
    {
        let _ = tx.send(Arc::new(event));
    }
}

/// Insert + broadcast for system notifications. The dedup key is the `code`,
/// so repeats within 24h collapse into a single row.
pub fn record_system(
    conn: &Connection,
    code: &str,
    message: &str,
    provider_id: Option<&str>,
    details: Option<&serde_json::Value>,
) -> Result<Option<i64>> {
    // Disabled: skip payload construction too.
    if !is_enabled() {
        return Ok(None);
    }
    let payload_ref = SystemPayloadRef {
        code,
        message,
        provider_id,
        details,
    };
    let payload_str = serde_json::to_string(&payload_ref)?;
    let changed = conn
        .prepare_cached(
            "INSERT OR IGNORE INTO notifications (kind, payload_json, dedup_key, provider_id) \
             VALUES (?1, ?2, ?3, ?4)",
        )?
        .execute(params![KIND_SYSTEM, payload_str, Some(code), provider_id])?;
    let id = if changed == 0 {
        conn.prepare_cached(
            "SELECT id FROM notifications \
             WHERE kind = ?1 AND dedup_key = ?2 AND date(created_at) = date('now') \
             LIMIT 1",
        )?
        .query_row(params![KIND_SYSTEM, code], |row| row.get(0))
        .optional()?
    } else {
        Some(conn.last_insert_rowid())
    };

    if let Some(id) = id
        && let Some(tx) = try_get_tx()
        && tx.receiver_count() > 0
    {
        let created_at = openproxy_db::notifications::get_created_at(conn, id)?
            .unwrap_or_else(|| chrono::Utc::now().to_rfc3339());
        let payload = serde_json::to_value(&payload_ref)?;
        let _ = tx.send(Arc::new(NotificationEvent {
            id,
            kind: KIND_SYSTEM.to_owned(),
            payload,
            created_at,
        }));
    }
    Ok(id)
}

/// [`insert_many`] plus the global gate: returns an empty result when
/// notifications are disabled. Transactional callers use this so the gate does
/// not have to live in the DAO-level `insert_many`.
pub fn insert_many_gated(
    conn: &Connection,
    kind: &str,
    rows: &[(serde_json::Value, Option<String>, Option<String>)],
) -> Result<Vec<(i64, serde_json::Value)>> {
    if !is_enabled() {
        return Ok(Vec::new());
    }
    let res = openproxy_db::notifications::insert_many(conn, kind, rows)
        .map_err(|e| anyhow::anyhow!(e.to_string()))?;
    Ok(res)
}

#[cfg(test)]
#[path = "../tests/unit/lib.rs"]
mod tests;
