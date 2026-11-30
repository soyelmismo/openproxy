//! In-memory routing snapshot: resolves the routing plan without hitting the
//! SQLite reader pool on the request hot path.
//!
//! `models`/`providers`/`accounts`/`combos`/`combo_targets` get materialised
//! once into compact `HashMap`s and the per-request `resolve` path becomes a
//! few hash lookups instead of 3-7 `SELECT`s plus a `spawn_blocking` hop.
//!
//! In-process freshness comes from atomic epochs bumped by SQLite's writer
//! hooks (`routing_config_epoch`, `routing_cooldown_epoch`). External-writer
//! detection (`file_version` / `PRAGMA data_version`) is amortised every ~2s
//! under `REBUILD.try_lock()` and never runs while holding `SNAP.write()`.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use openproxy_db::DbPool;
use openproxy_types::combos::{Combo, ComboTarget};
use openproxy_types::ids::{AccountId, ModelRowId};
use openproxy_types::{CoreError, ProviderId, RateLimitScope, Result};
use parking_lot::{Mutex, RwLock};

use super::{RoutingPlan, build_synthetic_combo};

const TARGET_FLAG_MODEL_ACTIVE: u8 = 1 << 0;
const TARGET_FLAG_PROVIDER_ACTIVE: u8 = 1 << 1;

/// One `combo_targets` row plus the fields `list_targets` needs for its
/// WHERE clause, kept per-row so resolve-time filtering stays pure.
struct TargetRow {
    target: ComboTarget,
    cooldown_until: Option<i64>,
    model_cooldown_until: Option<i64>,
    flags: u8,
}

#[derive(Default)]
pub struct RoutingSnapshot {
    /// `provider_id` -> (`model_id` -> lowest-`id` active model).
    models_by_provider_name: HashMap<Arc<str>, HashMap<Box<str>, ModelRowId>>,
    /// provider id -> (active, rate_limit_scope).
    providers: HashMap<Arc<str>, (bool, RateLimitScope)>,
    /// account id -> interned `provider_id`.
    accounts: HashMap<i64, Arc<str>>,
    /// combo name -> combo row.
    combos_by_name: HashMap<String, Combo>,
    /// combo id -> target rows sorted `priority_order, id`.
    combo_targets: HashMap<i64, Vec<TargetRow>>,
}

struct SnapshotState {
    db_key: String,
    config_version: u64,
    cooldown_version: u64,
    file_version: (u64, u64),
    write_epoch: u64,
    external_version: Option<u64>,
    snap: Arc<RoutingSnapshot>,
}

static SNAP: RwLock<Option<SnapshotState>> = RwLock::new(None);
static REBUILD: Mutex<()> = Mutex::new(());
static LAST_REBUILT: AtomicU64 = AtomicU64::new(0);
static LAST_EXTERNAL_CHECK: AtomicU64 = AtomicU64::new(0);

const MIN_REBUILD_MS: u64 = 50;
const EXTERNAL_CHECK_INTERVAL_MS: u64 = 2_000;

fn map_err(ctx: &'static str) -> impl FnOnce(rusqlite::Error) -> CoreError {
    move |e| CoreError::Internal(format!("routing snapshot {ctx}: {e}"))
}

fn parse_sqlite_ts_epoch(raw: &str) -> Option<i64> {
    const FORMATS: [&str; 4] = [
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%d %H:%M:%S%.f",
        "%Y-%m-%dT%H:%M:%SZ",
        "%Y-%m-%dT%H:%M:%S%.fZ",
    ];
    FORMATS
        .iter()
        .find_map(|fmt| chrono::NaiveDateTime::parse_from_str(raw, fmt).ok())
        .map(|dt| dt.and_utc().timestamp())
}

fn intern_provider(providers: &HashMap<Arc<str>, (bool, RateLimitScope)>, id: &str) -> Arc<str> {
    providers
        .get_key_value(id)
        .map_or_else(|| Arc::from(id), |(k, _)| Arc::clone(k))
}

fn build(pool: &DbPool) -> Result<RoutingSnapshot> {
    let conn = pool.reader();
    let mut snap = RoutingSnapshot::default();

    // Load providers first so models & accounts intern against the same `Arc<str>` keys.
    let mut stmt = conn
        .prepare("SELECT id, active, rate_limit_scope FROM providers")
        .map_err(map_err("providers"))?;
    {
        let mut rows = stmt.query([]).map_err(map_err("providers"))?;
        while let Some(r) = rows.next().map_err(map_err("providers"))? {
            let id_str = r
                .get_ref(0)
                .map_err(map_err("providers"))?
                .as_str()
                .map_err(|e| map_err("providers")(rusqlite::Error::from(e)))?;
            let active: i64 = r.get(1).map_err(map_err("providers"))?;
            let scope_str = r
                .get_ref(2)
                .map_err(map_err("providers"))?
                .as_str()
                .map_err(|e| map_err("providers")(rusqlite::Error::from(e)))?;
            snap.providers.insert(
                Arc::from(id_str),
                (
                    active != 0,
                    RateLimitScope::parse(scope_str).unwrap_or_default(),
                ),
            );
        }
    }

    let mut stmt = conn
        .prepare("SELECT id, model_id, provider_id FROM models WHERE active = 1 ORDER BY id ASC")
        .map_err(map_err("models"))?;
    {
        let mut rows = stmt.query([]).map_err(map_err("models"))?;
        while let Some(r) = rows.next().map_err(map_err("models"))? {
            let row_id: i64 = r.get(0).map_err(map_err("models"))?;
            let model_str = r
                .get_ref(1)
                .map_err(map_err("models"))?
                .as_str()
                .map_err(|e| map_err("models")(rusqlite::Error::from(e)))?;
            let provider_str = r
                .get_ref(2)
                .map_err(map_err("models"))?
                .as_str()
                .map_err(|e| map_err("models")(rusqlite::Error::from(e)))?;
            let prov_arc = intern_provider(&snap.providers, provider_str);
            snap.models_by_provider_name
                .entry(prov_arc)
                .or_default()
                .entry(Box::<str>::from(model_str))
                .or_insert(ModelRowId(row_id));
        }
    }

    let mut stmt = conn
        .prepare("SELECT id, provider_id FROM accounts")
        .map_err(map_err("accounts"))?;
    {
        let mut rows = stmt.query([]).map_err(map_err("accounts"))?;
        while let Some(r) = rows.next().map_err(map_err("accounts"))? {
            let id: i64 = r.get(0).map_err(map_err("accounts"))?;
            let provider_str = r
                .get_ref(1)
                .map_err(map_err("accounts"))?
                .as_str()
                .map_err(|e| map_err("accounts")(rusqlite::Error::from(e)))?;
            snap.accounts
                .insert(id, intern_provider(&snap.providers, provider_str));
        }
    }

    for combo in openproxy_db::combos::list_combos(&conn)? {
        snap.combos_by_name.insert(combo.name.clone(), combo);
    }

    let mut stmt = conn
        .prepare(
            "SELECT ct.id, ct.combo_id, ct.provider_id, ct.account_id, ct.model_row_id, \
             ct.sub_combo_id, ct.priority_order, ct.weight, p.rate_limit_scope, ct.active, \
             ct.cooldown_mode, ct.cooldown_base_secs, ct.cooldown_max_secs, ct.cooldown_factor, \
             ct.thinking_effort, ct.description, ct.selected_accounts, ct.client_profile, ct.reserve, \
             tc.cooldown_until, mc.model_cooldown_until, m.active \
             FROM combo_targets ct \
             INNER JOIN providers p ON p.id = ct.provider_id \
             LEFT JOIN target_cooldowns tc ON tc.combo_target_id = ct.id \
             LEFT JOIN models m ON m.id = ct.model_row_id \
             LEFT JOIN ( \
                 SELECT ct2.model_row_id, MAX(tc2.cooldown_until) AS model_cooldown_until \
                 FROM target_cooldowns tc2 \
                 INNER JOIN combo_targets ct2 ON ct2.id = tc2.combo_target_id \
                 WHERE ct2.model_row_id IS NOT NULL \
                   AND datetime(tc2.cooldown_until) > datetime('now') \
                 GROUP BY ct2.model_row_id \
             ) mc ON mc.model_row_id = ct.model_row_id \
             ORDER BY ct.combo_id, ct.priority_order ASC, ct.id ASC",
        )
        .map_err(map_err("targets"))?;
    {
        let rows = stmt
            .query_map([], |r| {
                let target = openproxy_db::combos::mapping::row_to_target(r)?;
                let cooldown_until = r
                    .get_ref(19)?
                    .as_str_or_null()?
                    .and_then(parse_sqlite_ts_epoch);
                let model_cooldown_until = r
                    .get_ref(20)?
                    .as_str_or_null()?
                    .and_then(parse_sqlite_ts_epoch);
                let mut flags = 0u8;
                if r.get::<_, Option<i64>>(21)?.unwrap_or(0) != 0 {
                    flags |= TARGET_FLAG_MODEL_ACTIVE;
                }
                Ok((
                    target.combo_id.0,
                    TargetRow {
                        target,
                        cooldown_until,
                        model_cooldown_until,
                        flags,
                    },
                ))
            })
            .map_err(map_err("targets"))?;
        for row in rows {
            let (combo_id, mut trow) = row.map_err(map_err("targets"))?;
            if let Some(&(p_active, _)) = snap.providers.get(trow.target.provider_id.as_str())
                && p_active
            {
                trow.flags |= TARGET_FLAG_PROVIDER_ACTIVE;
            }
            snap.combo_targets.entry(combo_id).or_default().push(trow);
        }
    }

    Ok(snap)
}

fn millis_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Amortised external-writer probe, run at most once every ~2s under
/// `REBUILD.try_lock()` and never holding `SNAP.write()` across SQLite I/O.
fn maybe_check_external_writer(
    pool: &DbPool,
    path_str: &str,
    cached_snap: Arc<RoutingSnapshot>,
    now_ms: u64,
) -> Result<Arc<RoutingSnapshot>> {
    let Some(_build_guard) = REBUILD.try_lock() else {
        return Ok(cached_snap);
    };
    if now_ms.saturating_sub(LAST_EXTERNAL_CHECK.load(Ordering::Acquire))
        < EXTERNAL_CHECK_INTERVAL_MS
    {
        return Ok(cached_snap);
    }
    LAST_EXTERNAL_CHECK.store(now_ms, Ordering::Release);

    let file_v = pool.file_version();
    let write_v = pool.write_epoch();
    let baseline = {
        let guard = SNAP.read();
        guard.as_ref().filter(|st| st.db_key == path_str).map(|st| {
            (
                st.file_version,
                st.write_epoch,
                st.external_version,
                Arc::clone(&st.snap),
            )
        })
    };
    let Some((prev_file_v, prev_write_v, prev_ext_v, current_snap)) = baseline else {
        return Ok(cached_snap);
    };
    if prev_file_v == file_v {
        return Ok(current_snap);
    }

    // Call `pool.external_version()` (`PRAGMA data_version`) outside `SNAP.write()`.
    let external_write = if prev_write_v == write_v {
        true
    } else {
        prev_ext_v != pool.external_version()
    };
    if !external_write {
        let mut guard = SNAP.write();
        if let Some(st) = guard.as_mut()
            && st.db_key == path_str
        {
            st.file_version = file_v;
            st.write_epoch = write_v;
        }
        return Ok(current_snap);
    }

    let config_v = openproxy_db::routing_config_epoch();
    let cooldown_v = openproxy_db::routing_cooldown_epoch();
    let ext_v = pool.external_version();
    let snap = Arc::new(build(pool)?);
    *SNAP.write() = Some(SnapshotState {
        db_key: path_str.to_owned(),
        config_version: config_v,
        cooldown_version: cooldown_v,
        file_version: file_v,
        write_epoch: write_v,
        external_version: ext_v,
        snap: Arc::clone(&snap),
    });
    LAST_REBUILT.store(millis_now(), Ordering::Release);
    Ok(snap)
}

/// Current snapshot, using a lock-free atomic check + shared `SNAP.read()` on
/// the hot path (no `stat(2)` per request).
fn get_snapshot(pool: &DbPool) -> Result<Arc<RoutingSnapshot>> {
    let path_str = pool.path_str();
    let config_v = openproxy_db::routing_config_epoch();
    let cooldown_v = openproxy_db::routing_cooldown_epoch();

    {
        let guard = SNAP.read();
        if let Some(st) = guard.as_ref()
            && st.db_key == path_str
            && st.config_version == config_v
            && (st.cooldown_version == cooldown_v
                || millis_now().saturating_sub(LAST_REBUILT.load(Ordering::Acquire))
                    < MIN_REBUILD_MS)
        {
            let snap = Arc::clone(&st.snap);
            drop(guard);
            let now_ms = millis_now();
            if now_ms.saturating_sub(LAST_EXTERNAL_CHECK.load(Ordering::Relaxed))
                >= EXTERNAL_CHECK_INTERVAL_MS
            {
                return maybe_check_external_writer(pool, path_str, snap, now_ms);
            }
            return Ok(snap);
        }
    }

    let key = path_str.to_owned();
    let _build_guard = REBUILD.lock();
    let config_v = openproxy_db::routing_config_epoch();
    let cooldown_v = openproxy_db::routing_cooldown_epoch();
    {
        let guard = SNAP.read();
        if let Some(st) = guard.as_ref()
            && st.db_key == key
            && st.config_version == config_v
            && (st.cooldown_version == cooldown_v
                || millis_now().saturating_sub(LAST_REBUILT.load(Ordering::Acquire))
                    < MIN_REBUILD_MS)
        {
            return Ok(Arc::clone(&st.snap));
        }
    }

    let file_v = pool.file_version();
    let write_v = pool.write_epoch();
    let ext_v = pool.external_version();
    let snap = Arc::new(build(pool)?);
    let now_ms = millis_now();
    *SNAP.write() = Some(SnapshotState {
        db_key: key,
        config_version: config_v,
        cooldown_version: cooldown_v,
        file_version: file_v,
        write_epoch: write_v,
        external_version: ext_v,
        snap: Arc::clone(&snap),
    });
    LAST_REBUILT.store(now_ms, Ordering::Release);
    LAST_EXTERNAL_CHECK.store(now_ms, Ordering::Release);
    Ok(snap)
}

fn strip_prefix<'a>(snap: &RoutingSnapshot, model_str: &'a str) -> (&'a str, Option<&'a str>) {
    if model_str.starts_with("combo:") {
        return (model_str, None);
    }
    let Some((prefix, rest)) = model_str.split_once('/') else {
        return (model_str, None);
    };
    if prefix.is_empty() {
        return (model_str, None);
    }
    if snap.providers.contains_key(prefix) {
        (rest, Some(prefix))
    } else {
        (model_str, None)
    }
}

fn target_row_active(r: &TargetRow, now_ts: Option<i64>) -> bool {
    if !r.target.active || (r.flags & TARGET_FLAG_PROVIDER_ACTIVE) == 0 {
        return false;
    }
    match (r.target.model_row_id, r.target.sub_combo_id) {
        (None, None) => return false,
        (Some(_), _) if (r.flags & TARGET_FLAG_MODEL_ACTIVE) == 0 => return false,
        _ => {}
    }
    if let (Some(c), Some(now)) = (r.cooldown_until, now_ts)
        && c > now
    {
        return false;
    }
    if let (Some(mc), Some(now)) = (r.model_cooldown_until, now_ts)
        && mc > now
    {
        return false;
    }
    true
}

/// Snapshot-based `resolve_with_options`. Falls back to `Err` only when the
/// snapshot itself fails to build (caller then uses the SQL path).
pub fn resolve_with_options_snap(
    pool: &DbPool,
    model_str: &str,
    provider_override: Option<&str>,
    account_override: Option<AccountId>,
) -> Result<RoutingPlan> {
    let snap = get_snapshot(pool)?;
    let (stripped, mut provider_prefix) = strip_prefix(&snap, model_str);
    if provider_prefix.is_none()
        && let Some(po) = provider_override
    {
        provider_prefix = Some(po);
    }

    // Mirror of the SQL policy in `resolve_with_options`: bare names resolve
    // only as the same-named combo; direct dispatch needs an explicit
    // provider prefix or pin.
    if let Some(prefix) = provider_prefix
        && let Some(plan) = try_resolve_direct(&snap, stripped, prefix, account_override)
    {
        return Ok(plan);
    }

    let combo_name = stripped.strip_prefix("combo:").unwrap_or(stripped);
    if let Some(combo) = snap.combos_by_name.get(combo_name) {
        let rows = snap
            .combo_targets
            .get(&combo.id.0)
            .map_or(&[][..], Vec::as_slice);
        let now_ts = rows
            .iter()
            .any(|r| r.cooldown_until.is_some() || r.model_cooldown_until.is_some())
            .then(|| chrono::Utc::now().timestamp());
        let mut targets: Vec<ComboTarget> = rows
            .iter()
            .filter(|r| target_row_active(r, now_ts))
            .map(|r| r.target.clone())
            .collect();
        if let Some(aid) = account_override {
            pin_account(&snap, &mut targets, aid);
        }
        return Ok(RoutingPlan::Combo {
            combo_id: combo.id,
            combo_name: combo.name.clone(),
            strategy: combo.strategy,
            race_size: combo.race_size,
            targets,
        });
    }

    let hint = if combo_name == stripped {
        None
    } else {
        Some(format!("combo:{combo_name}"))
    };
    Ok(RoutingPlan::NotFound {
        model: model_str.to_string(),
        hint,
    })
}

fn try_resolve_direct(
    snap: &RoutingSnapshot,
    model_id: &str,
    prefix: &str,
    account_override: Option<AccountId>,
) -> Option<RoutingPlan> {
    let row_id = *snap
        .models_by_provider_name
        .get(prefix)
        .and_then(|by_model| by_model.get(model_id))?;
    let (active, scope) = snap
        .providers
        .get(prefix)
        .copied()
        .unwrap_or((false, RateLimitScope::default()));
    if !active {
        return None;
    }
    let account_id = if let Some(aid) = account_override {
        match snap.accounts.get(&aid.0) {
            Some(prov) if prov.as_ref() == prefix => Some(aid),
            Some(_) => {
                tracing::warn!(
                    account_id = aid.0,
                    provider_id = prefix,
                    "pinned account does not belong to provider, falling back to auto-rotation"
                );
                None
            }
            None => None,
        }
    } else {
        None
    };
    let (combo, targets) =
        build_synthetic_combo(ProviderId::new(prefix), account_id, row_id, scope);
    Some(RoutingPlan::Combo {
        combo_id: combo.id,
        combo_name: combo.name,
        strategy: combo.strategy,
        race_size: combo.race_size,
        targets,
    })
}

fn pin_account(snap: &RoutingSnapshot, targets: &mut Vec<ComboTarget>, aid: AccountId) {
    let Some(prov) = snap.accounts.get(&aid.0) else {
        return;
    };
    let prov = prov.as_ref();
    if targets.iter().any(|t| t.provider_id.as_str() == prov) {
        for t in targets.iter_mut() {
            if t.provider_id.as_str() == prov {
                t.account_id = Some(aid);
            }
        }
        targets.retain(|t| t.provider_id.as_str() == prov || t.sub_combo_id.is_some());
    }
}

#[cfg(test)]
#[path = "../../tests/unit/routing__snapshot_tests.rs"]
mod tests;
