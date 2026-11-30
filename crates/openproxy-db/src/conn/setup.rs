//! SQLite connection setup, pragmas, cache hooks, and file permissions.

use openproxy_types::Result;
use openproxy_types::config::SqliteSynchronous;
use rusqlite::{Connection, OpenFlags};
use std::path::Path;
use std::sync::Arc;

use super::{bump_routing_config_epoch, bump_routing_cooldown_epoch};

pub(super) fn configure_temp_dir(conn: &Connection, path: &Path) {
    if let Some(parent) = path.parent() {
        let p_str = parent.to_string_lossy();
        if !p_str.is_empty() {
            let _ = conn.pragma_update(None, "temp_store_directory", &*p_str);
        }
    }
}

/// Install the commit + update hooks that keep read-side caches (routing
/// snapshot, account cache) in sync with the writer. Called at pool open
/// AND inside `reopen()` — a reopened `Connection` is a fresh SQLite handle
/// and loses every hook installed on the old one, so skipping this would
/// silently freeze the caches after a VACUUM/repair reopen.
pub(super) fn install_cache_hooks(
    writer: &mut Connection,
    epoch: &Arc<std::sync::atomic::AtomicU64>,
) {
    {
        let epoch = Arc::clone(epoch);
        if let Err(e) = writer.commit_hook(Some(move || {
            epoch.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            false
        })) {
            debug_assert!(false, "commit_hook install failed: {e}");
        }
    }

    // Update hook bumps per-surface epochs by table name, covering every
    // write path — including raw `execute` calls that bypass the helper
    // functions. `accounts` feeds the pipeline's get_account cache; the
    // routing tables feed the in-memory routing snapshot. A rolled-back
    // transaction still bumps (harmless extra rebuild, never staleness).
    fn table_epoch_hook(_action: rusqlite::hooks::Action, _db: &str, table: &str, _rowid: i64) {
        match table {
            "accounts" => crate::accounts::bump_epoch(),
            "target_cooldowns" => bump_routing_cooldown_epoch(),
            "models" | "providers" | "combos" | "combo_targets" => bump_routing_config_epoch(),
            _ => {}
        }
    }
    if let Err(e) = writer.update_hook(Some(table_epoch_hook)) {
        debug_assert!(false, "update_hook install failed: {e}");
    }
}

/// Tune SQLite's per-connection lookaside allocator before any SQL executes.
///
/// Must be called on a freshly opened connection (before any statement or
/// PRAGMA runs), otherwise SQLite returns `SQLITE_BUSY` if lookaside slots
/// are in use. Passing `(0, 0)` disables lookaside completely (probe);
/// `(128, 64)` caps reader lookaside at 8 KiB instead of SQLite's ~150 KiB default.
fn configure_lookaside(conn: &Connection, slot_size: std::ffi::c_int, slot_count: std::ffi::c_int) {
    // SAFETY: `conn.handle()` returns the valid `sqlite3*` owned by `conn`.
    // `SQLITE_DBCONFIG_LOOKASIDE` takes `(void* buf, int sz, int cnt)`; passing
    // NULL lets SQLite manage the buffer (or disable lookaside when 0).
    unsafe {
        let _ = rusqlite::ffi::sqlite3_db_config(
            conn.handle(),
            rusqlite::ffi::SQLITE_DBCONFIG_LOOKASIDE,
            std::ptr::null_mut::<std::ffi::c_void>(),
            slot_size,
            slot_count,
        );
    }
}

pub(super) fn open_and_configure_reader(
    path: &Path,
    flags: OpenFlags,
    idx: usize,
    synchronous: SqliteSynchronous,
    verb: &str,
) -> Result<Connection> {
    let reader = Connection::open_with_flags(path, flags).map_err(
        crate::error::map_db_error_ctx(format!("{verb} reader {idx} for {}", path.display())),
    )?;
    configure_lookaside(&reader, 128, 64);
    configure_connection(&reader, false, synchronous)?;
    Ok(reader)
}

pub(super) fn open_and_configure_probe(
    path: &Path,
    flags: OpenFlags,
    synchronous: SqliteSynchronous,
    verb: &str,
) -> Result<Connection> {
    let probe = Connection::open_with_flags(path, flags).map_err(
        crate::error::map_db_error_ctx(format!("{verb} probe for {}", path.display())),
    )?;
    configure_lookaside(&probe, 0, 0);
    configure_connection(&probe, false, synchronous)?;
    probe
        .execute_batch("PRAGMA cache_size = -16;")
        .map_err(crate::error::map_db_error)?;
    probe.set_prepared_statement_cache_capacity(1);
    Ok(probe)
}

/// Apply the standard pragmas required by spec §8/§9.
///
/// # Durability Note
/// In WAL mode, `PRAGMA synchronous = FULL` issues an fsync on each transaction
/// commit as well as on WAL checkpoints, significantly reducing the risk of
/// journal corruption or lost committed transactions during ungraceful power loss
/// or OS crashes. However, no software setting can guarantee absolute power-loss
/// immunity: durability is ultimately bounded by the underlying storage device
/// honoring fsync/flush commands (e.g. disk drive write caches).
/// `PRAGMA synchronous = NORMAL` skips fsync on regular WAL commits (syncing only
/// during checkpoints), providing higher throughput at the expense of potential
/// loss of the most recent transactions if power fails before a checkpoint completes.
pub(super) fn configure_connection(
    conn: &Connection,
    is_writer: bool,
    synchronous: SqliteSynchronous,
) -> Result<()> {
    let _ = conn.pragma_update(None, "auto_vacuum", "INCREMENTAL");
    let _ = conn.pragma_update(None, "journal_mode", "WAL");
    let sync_val = synchronous.as_pragma_str();
    let cache_kb = if is_writer { -512 } else { -256 };
    conn.execute_batch(&format!(
        "PRAGMA foreign_keys = ON; \
         PRAGMA busy_timeout = 5000; \
         PRAGMA synchronous = {sync_val}; \
         PRAGMA wal_autocheckpoint = 1000; \
         PRAGMA journal_size_limit = 4194304; \
         PRAGMA mmap_size = 0; \
         PRAGMA cache_size = {cache_kb}; \
         PRAGMA temp_store = FILE;",
    ))
    .map_err(crate::error::map_db_error)?;
    conn.set_prepared_statement_cache_capacity(if is_writer { 32 } else { 16 });
    #[cfg(feature = "sql-profile")]
    crate::sql_profile::install(conn);
    Ok(())
}

/// Tighten the payment database and its WAL/SHM sidecars to owner-only
/// permissions (0600), mirroring the master key file rule.
///
/// ROOT FIX (audit A6-03): SQLite creates these files with the process
/// umask (typically 0644 — verified: db AND wal were world-readable while
/// holding payer emails, amounts, tx hashes, receipt hashes and minted-key
/// ciphertexts). Failures are logged, never fatal: a read-only filesystem
/// or an exotic platform must not prevent the server from starting.
#[cfg(unix)]
pub(super) fn restrict_db_file_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let mut candidates = vec![path.to_path_buf()];
    if let Some(stem) = path.file_name().and_then(|n| n.to_str()) {
        candidates.push(path.with_file_name(format!("{stem}-wal")));
        candidates.push(path.with_file_name(format!("{stem}-shm")));
    }
    for candidate in candidates {
        let Ok(meta) = std::fs::metadata(&candidate) else {
            continue;
        };
        let mode = meta.permissions().mode();
        if mode & 0o077 != 0 {
            let mut perms = meta.permissions();
            perms.set_mode(mode & 0o600);
            if let Err(e) = std::fs::set_permissions(&candidate, perms) {
                tracing::warn!(
                    path = %candidate.display(),
                    error = %e,
                    "could not restrict database file permissions to 0600"
                );
            }
        }
    }
}

#[cfg(not(unix))]
pub(super) fn restrict_db_file_permissions(_path: &Path) {}

pub(super) struct StackSql {
    buf: [u8; 64],
    len: usize,
}

impl StackSql {
    pub(super) fn format_savepoint_cmd(prefix: &str, id: u64) -> Self {
        use std::fmt::Write as _;
        let mut s = Self {
            buf: [0u8; 64],
            len: 0,
        };
        let _ = write!(s, "{prefix} openproxy_sp_{id};");
        s
    }

    pub(super) fn as_str(&self) -> &str {
        std::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
    }
}

impl std::fmt::Write for StackSql {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        let bytes = s.as_bytes();
        let end = self.len.checked_add(bytes.len()).ok_or(std::fmt::Error)?;
        if end > self.buf.len() {
            return Err(std::fmt::Error);
        }
        self.buf[self.len..end].copy_from_slice(bytes);
        self.len = end;
        Ok(())
    }
}
