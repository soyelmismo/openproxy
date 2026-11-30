//! In-memory routing snapshot: resolves the routing plan without hitting the
//! SQLite reader pool on the request hot path.
//!
//! Split into two decoupled layers:
//! - [`CatalogSnapshot`]: `providers`, `models`, `accounts`, `combos`, and
//!   `combo_targets`. Rebuilt **only** when `routing_config_epoch()` advances
//!   or an external writer is confirmed (`Some(a) != Some(b)`).
//! - [`CooldownOverlay`]: active `target_cooldowns` keyed by `combo_target_id`
//!   and aggregated by `model_row_id`. Refreshed on `routing_cooldown_epoch()`
//!   without re-reading `models`, `accounts`, `combos`, or `combo_targets`.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use openproxy_db::DbPool;
use openproxy_types::combos::{Combo, ComboTarget};
use openproxy_types::ids::{AccountId, ComboTargetId, ModelRowId};
use openproxy_types::{CoreError, ProviderId, RateLimitScope, Result};
use parking_lot::{Mutex, RwLock};

use super::{RoutingPlan, build_synthetic_combo};

const TARGET_FLAG_MODEL_ACTIVE: u8 = 1 << 0;
const TARGET_FLAG_PROVIDER_ACTIVE: u8 = 1 << 1;

/// One `combo_targets` row plus static activity flags; cooldowns live in
/// [`CooldownOverlay`] so 429 bursts never rebuild the catalog.
struct TargetRow {
    target: ComboTarget,
    flags: u8,
}

#[derive(Default)]
struct CatalogSnapshot {
    /// `provider_id` -> (`model_id` -> lowest-`id` active model).
    models_by_provider_name: HashMap<Arc<str>, HashMap<Arc<str>, ModelRowId>>,
    /// `model_row_id` -> (`provider_id`, `model_id`) for O(1) unary target lookup.
    model_by_row_id: HashMap<i64, (Arc<str>, Arc<str>)>,
    /// provider id -> (active, rate_limit_scope).
    providers: HashMap<Arc<str>, (bool, RateLimitScope)>,
    /// account id -> interned `provider_id`.
    accounts: HashMap<i64, Arc<str>>,
    /// combo name -> combo row.
    combos_by_name: HashMap<String, Combo>,
    /// combo id -> target rows sorted `priority_order, id`.
    combo_targets: HashMap<i64, Vec<TargetRow>>,
    /// `combo_target_id` -> `model_row_id` for projecting target cooldowns to models.
    target_model_row: HashMap<i64, i64>,
}

#[derive(Default)]
struct CooldownOverlay {
    /// `combo_target_id` -> `cooldown_until` UTC epoch seconds.
    by_target: HashMap<i64, i64>,
    /// `model_row_id` -> max `cooldown_until` UTC epoch seconds across targets.
    by_model: HashMap<i64, i64>,
}

impl CooldownOverlay {
    fn is_empty(&self) -> bool {
        self.by_target.is_empty() && self.by_model.is_empty()
    }
}

#[derive(Default)]
pub struct RoutingSnapshot {
    catalog: Arc<CatalogSnapshot>,
    cooldowns: Arc<CooldownOverlay>,
}

struct SnapshotState {
    db_key: String,
    config_version: u64,
    cooldown_version: u64,
    file_version: (u64, u64),
    write_epoch: u64,
    external_version: Option<u64>,
    catalog: Arc<CatalogSnapshot>,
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

fn build_catalog(pool: &DbPool) -> Result<CatalogSnapshot> {
    let conn = pool.reader();
    let mut catalog = CatalogSnapshot::default();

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
            catalog.providers.insert(
                Arc::from(id_str),
                (
                    active != 0,
                    RateLimitScope::parse(scope_str).unwrap_or_default(),
                ),
            );
        }
    }

    let mut stmt = conn
        .prepare("SELECT id, model_id, provider_id, active FROM models ORDER BY id ASC")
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
            let active: i64 = r.get(3).map_err(map_err("models"))?;
            let prov_arc = intern_provider(&catalog.providers, provider_str);
            let model_arc: Arc<str> = Arc::from(model_str);
            catalog
                .model_by_row_id
                .insert(row_id, (Arc::clone(&prov_arc), Arc::clone(&model_arc)));
            if active != 0 {
                catalog
                    .models_by_provider_name
                    .entry(prov_arc)
                    .or_default()
                    .entry(model_arc)
                    .or_insert(ModelRowId(row_id));
            }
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
            catalog
                .accounts
                .insert(id, intern_provider(&catalog.providers, provider_str));
        }
    }

    for combo in openproxy_db::combos::list_combos(&conn)? {
        catalog.combos_by_name.insert(combo.name.clone(), combo);
    }

    let mut stmt = conn
        .prepare(
            "SELECT ct.id, ct.combo_id, ct.provider_id, ct.account_id, ct.model_row_id,              ct.sub_combo_id, ct.priority_order, ct.weight, p.rate_limit_scope, ct.active,              ct.cooldown_mode, ct.cooldown_base_secs, ct.cooldown_max_secs, ct.cooldown_factor,              ct.thinking_effort, ct.description, ct.selected_accounts, ct.client_profile, ct.reserve,              m.active              FROM combo_targets ct              INNER JOIN providers p ON p.id = ct.provider_id              LEFT JOIN models m ON m.id = ct.model_row_id              ORDER BY ct.combo_id, ct.priority_order ASC, ct.id ASC",
        )
        .map_err(map_err("targets"))?;
    {
        let rows = stmt
            .query_map([], |r| {
                let target = openproxy_db::combos::mapping::row_to_target(r)?;
                let mut flags = 0u8;
                if r.get::<_, Option<i64>>(19)?.unwrap_or(0) != 0 {
                    flags |= TARGET_FLAG_MODEL_ACTIVE;
                }
                Ok((target.combo_id.0, TargetRow { target, flags }))
            })
            .map_err(map_err("targets"))?;
        for row in rows {
            let (combo_id, mut trow) = row.map_err(map_err("targets"))?;
            if let Some(mr) = trow.target.model_row_id {
                catalog.target_model_row.insert(trow.target.id.0, mr.0);
            }
            if let Some(&(p_active, _)) = catalog.providers.get(trow.target.provider_id.as_str())
                && p_active
            {
                trow.flags |= TARGET_FLAG_PROVIDER_ACTIVE;
            }
            catalog
                .combo_targets
                .entry(combo_id)
                .or_default()
                .push(trow);
        }
    }

    Ok(catalog)
}

/// Lightweight overlay query touching ONLY `target_cooldowns` (zero scans of
/// `models`, `accounts`, `combos`, or `combo_targets`).
fn build_cooldowns(pool: &DbPool, catalog: &CatalogSnapshot) -> Result<CooldownOverlay> {
    let conn = pool.reader();
    let mut overlay = CooldownOverlay::default();
    let mut stmt = conn
        .prepare_cached(
            "SELECT combo_target_id, cooldown_until FROM target_cooldowns              WHERE datetime(cooldown_until) > datetime('now')",
        )
        .map_err(map_err("cooldowns"))?;
    let mut rows = stmt.query([]).map_err(map_err("cooldowns"))?;
    while let Some(r) = rows.next().map_err(map_err("cooldowns"))? {
        let target_id: i64 = r.get(0).map_err(map_err("cooldowns"))?;
        let Some(until) = r
            .get_ref(1)
            .map_err(map_err("cooldowns"))?
            .as_str_or_null()
            .map_err(|e| map_err("cooldowns")(rusqlite::Error::from(e)))?
            .and_then(parse_sqlite_ts_epoch)
        else {
            continue;
        };
        overlay.by_target.insert(target_id, until);
        if let Some(&model_row_id) = catalog.target_model_row.get(&target_id) {
            overlay
                .by_model
                .entry(model_row_id)
                .and_modify(|cur| {
                    if until > *cur {
                        *cur = until;
                    }
                })
                .or_insert(until);
        }
    }
    Ok(overlay)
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
    // Treat `None` (lock busy on probe) as inconclusive so transient contention
    // never triggers a full catalog rebuild.
    let cur_ext_v = pool.external_version();
    let external_write = if prev_write_v == write_v {
        match (prev_ext_v, cur_ext_v) {
            (Some(a), Some(b)) => a != b,
            (None, None) => true,
            _ => false,
        }
    } else {
        matches!((prev_ext_v, cur_ext_v), (Some(a), Some(b)) if a != b)
    };
    if !external_write {
        let mut guard = SNAP.write();
        if let Some(st) = guard.as_mut()
            && st.db_key == path_str
        {
            st.file_version = file_v;
            st.write_epoch = write_v;
            if cur_ext_v.is_some() {
                st.external_version = cur_ext_v;
            }
        }
        return Ok(current_snap);
    }

    let config_v = openproxy_db::routing_config_epoch();
    let cooldown_v = openproxy_db::routing_cooldown_epoch();
    let ext_v = cur_ext_v.or_else(|| pool.external_version());
    let catalog = Arc::new(build_catalog(pool)?);
    let cooldowns = Arc::new(build_cooldowns(pool, &catalog)?);
    let snap = Arc::new(RoutingSnapshot {
        catalog: Arc::clone(&catalog),
        cooldowns,
    });
    *SNAP.write() = Some(SnapshotState {
        db_key: path_str.to_owned(),
        config_version: config_v,
        cooldown_version: cooldown_v,
        file_version: file_v,
        write_epoch: write_v,
        external_version: ext_v,
        catalog,
        snap: Arc::clone(&snap),
    });
    LAST_REBUILT.store(millis_now(), Ordering::Release);
    Ok(snap)
}

/// Current snapshot, using a lock-free atomic check + shared `SNAP.read()` on
/// the hot path (no `stat(2)` per request). When only `routing_cooldown_epoch`
/// changed, refreshes ONLY [`CooldownOverlay`] while reusing `Arc<CatalogSnapshot>`.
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
    let existing_catalog = {
        let guard = SNAP.read();
        if let Some(st) = guard.as_ref()
            && st.db_key == key
            && st.config_version == config_v
        {
            if st.cooldown_version == cooldown_v
                || millis_now().saturating_sub(LAST_REBUILT.load(Ordering::Acquire))
                    < MIN_REBUILD_MS
            {
                return Ok(Arc::clone(&st.snap));
            }
            Some(Arc::clone(&st.catalog))
        } else {
            None
        }
    };

    let catalog = match existing_catalog {
        Some(cat) => cat,
        None => Arc::new(build_catalog(pool)?),
    };
    let cooldowns = Arc::new(build_cooldowns(pool, &catalog)?);
    let snap = Arc::new(RoutingSnapshot {
        catalog: Arc::clone(&catalog),
        cooldowns,
    });
    let file_v = pool.file_version();
    let write_v = pool.write_epoch();
    let ext_v = pool.external_version();
    let now_ms = millis_now();
    *SNAP.write() = Some(SnapshotState {
        db_key: key,
        config_version: config_v,
        cooldown_version: cooldown_v,
        file_version: file_v,
        write_epoch: write_v,
        external_version: ext_v,
        catalog,
        snap: Arc::clone(&snap),
    });
    LAST_REBUILT.store(now_ms, Ordering::Release);
    LAST_EXTERNAL_CHECK.store(now_ms, Ordering::Release);
    Ok(snap)
}

/// Strictly cache-only O(1) lookup of `(provider_id, model_id)` by `ModelRowId`
/// from the active routing catalog snapshot. Never calls `get_snapshot`,
/// `REBUILD`, or `pool.reader()` so callers already holding a `ReaderGuard`
/// cannot deadlock and cleanly fall back to SQL on a cold or stale cache.
pub(crate) fn lookup_model_by_row_id(
    pool: &DbPool,
    row_id: ModelRowId,
) -> Option<(ProviderId, String)> {
    let path_str = pool.path_str();
    let config_v = openproxy_db::routing_config_epoch();
    let guard = SNAP.read();
    let st = guard.as_ref()?;
    if st.db_key != path_str || st.config_version != config_v {
        return None;
    }
    let (prov, model) = st.catalog.model_by_row_id.get(&row_id.0)?;
    Some((ProviderId::new(prov.as_ref()), model.as_ref().to_owned()))
}

/// O(1) in-memory cooldown check from [`CooldownOverlay`]. Returns `None` only
/// if the snapshot failed to build (caller falls back to SQL).
pub(crate) fn is_target_cooling_down_snap(pool: &DbPool, target_id: ComboTargetId) -> Option<bool> {
    let snap = get_snapshot(pool).ok()?;
    let Some(&until) = snap.cooldowns.by_target.get(&target_id.0) else {
        return Some(false);
    };
    Some(until > chrono::Utc::now().timestamp())
}

/// Non-blocking O(1) cooldown check using only an already-fresh in-memory
/// snapshot (never acquires a SQLite reader or rebuilds on an async worker).
pub(crate) fn is_target_cooling_down_snap_cached(
    pool: &DbPool,
    target_id: ComboTargetId,
) -> Option<bool> {
    let path_str = pool.path_str();
    let config_v = openproxy_db::routing_config_epoch();
    let cooldown_v = openproxy_db::routing_cooldown_epoch();
    let snap = {
        let guard = SNAP.read();
        let st = guard.as_ref()?;
        if st.db_key != path_str
            || st.config_version != config_v
            || (st.cooldown_version != cooldown_v
                && millis_now().saturating_sub(LAST_REBUILT.load(Ordering::Acquire))
                    >= MIN_REBUILD_MS)
        {
            return None;
        }
        Arc::clone(&st.snap)
    };
    let Some(&until) = snap.cooldowns.by_target.get(&target_id.0) else {
        return Some(false);
    };
    Some(until > chrono::Utc::now().timestamp())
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
    if snap.catalog.providers.contains_key(prefix) {
        (rest, Some(prefix))
    } else {
        (model_str, None)
    }
}

fn target_row_active(r: &TargetRow, cooldowns: &CooldownOverlay, now_ts: Option<i64>) -> bool {
    if !r.target.active || (r.flags & TARGET_FLAG_PROVIDER_ACTIVE) == 0 {
        return false;
    }
    match (r.target.model_row_id, r.target.sub_combo_id) {
        (None, None) => return false,
        (Some(_), _) if (r.flags & TARGET_FLAG_MODEL_ACTIVE) == 0 => return false,
        _ => {}
    }
    if let Some(now) = now_ts {
        if let Some(&c) = cooldowns.by_target.get(&r.target.id.0)
            && c > now
        {
            return false;
        }
        if let Some(mr) = r.target.model_row_id
            && let Some(&mc) = cooldowns.by_model.get(&mr.0)
            && mc > now
        {
            return false;
        }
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
    if let Some(combo) = snap.catalog.combos_by_name.get(combo_name) {
        let rows = snap
            .catalog
            .combo_targets
            .get(&combo.id.0)
            .map_or(&[][..], Vec::as_slice);
        let now_ts = (!snap.cooldowns.is_empty()).then(|| chrono::Utc::now().timestamp());
        let mut targets: Vec<ComboTarget> = rows
            .iter()
            .filter(|r| target_row_active(r, &snap.cooldowns, now_ts))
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
        .catalog
        .models_by_provider_name
        .get(prefix)
        .and_then(|by_model| by_model.get(model_id))?;
    let (active, scope) = snap
        .catalog
        .providers
        .get(prefix)
        .copied()
        .unwrap_or((false, RateLimitScope::default()));
    if !active {
        return None;
    }
    let account_id = if let Some(aid) = account_override {
        match snap.catalog.accounts.get(&aid.0) {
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
    let Some(prov) = snap.catalog.accounts.get(&aid.0) else {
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
