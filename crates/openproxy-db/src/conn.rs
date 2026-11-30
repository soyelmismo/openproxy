//! SQLite connection pool.
//!
//! One serialized writer and independently opened reader connections. Cloning
//! the pool shares ownership, not the readers' underlying SQLite handles.
//!
//! This avoids adding `r2d2` / `r2d2_sqlite` deps for the MVP. If we ever need
//! concurrent writers, swap the writer field for a real pool.

use openproxy_types::config::SqliteSynchronous;
use openproxy_types::{CoreError, Result};
use parking_lot::Mutex;
use rusqlite::{Connection, OpenFlags};
use std::path::Path;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

mod setup;

use crate::error::with_busy_retry;
use setup::{
    StackSql, configure_connection, configure_temp_dir, install_cache_hooks,
    open_and_configure_probe, open_and_configure_reader, restrict_db_file_permissions,
};

/// Alias for the writer guard returned by [`DbPool::writer`].
pub type WriterGuard<'a> = parking_lot::MutexGuard<'a, Connection>;

/// Alias for the reader guard returned by [`DbPool::reader`].
pub type ReaderGuard<'a> = parking_lot::MutexGuard<'a, Connection>;

/// Alias for the owned writer guard returned by [`DbPool::writer_guard`].
pub type ArcWriterGuard = parking_lot::ArcMutexGuard<parking_lot::RawMutex, Connection>;

/// Alias for the owned reader guard returned by [`DbPool::reader_guard`].
pub type ArcReaderGuard = parking_lot::ArcMutexGuard<parking_lot::RawMutex, Connection>;

/// One serialized writer and bounded independent readers, each mutex-protected
/// because rusqlite connections are Send but not Sync.
#[derive(Clone)]
pub struct DbPool {
    writer: Arc<Mutex<Connection>>,
    readers: Arc<Vec<Arc<Mutex<Connection>>>>,
    next_reader: Arc<AtomicUsize>,
    read_admission: Arc<tokio::sync::Semaphore>,
    write_admission: Arc<tokio::sync::Semaphore>,
    /// Path of the SQLite file. [`DbPool::open_connection`] needs it to open an
    /// extra owned `Connection`, since `Connection` is not `Clone` and a second
    /// handle requires opening the file again.
    path: Arc<Path>,
    /// Pre-computed `<path>-wal` sidecar path so [`DbPool::file_version`] can
    /// stat the WAL file without allocating an `OsString` on every request.
    wal_path: Arc<Path>,
    /// Pre-computed UTF-8 string representation of `path` for zero-allocation
    /// cache key comparisons on the routing hot path.
    path_str: Arc<str>,
    synchronous: SqliteSynchronous,
    /// Monotonic epoch bumped by the writer connection's commit hook on
    /// every COMMIT. Read-side caches (routing snapshot, account cache) key
    /// on (epoch) and rebuild when it moves — `PRAGMA data_version` does not
    /// observe same-process commits, so this counter is the correctness
    /// anchor for in-process writes.
    epoch: Arc<std::sync::atomic::AtomicU64>,
    /// Dedicated probe connection for `PRAGMA data_version`, the mirror
    /// signal of `epoch`: it moves ONLY on commits made by *other*
    /// connections/processes. Together the two classify any file change:
    /// epoch moved → internal, data_version moved → external, both → mixed.
    /// `None` when the pool has no on-disk path worth probing.
    probe: Option<Arc<Mutex<Connection>>>,
    _cleanup: Option<Arc<crate::testing::TempDir>>,
}

/// Routing-surface epochs bumped by the writer's update hook. `CONFIG`
/// covers `models`, `providers`, `combos`, `combo_targets`: a bump
/// invalidates the routing snapshot immediately. `COOLDOWN` covers
/// `target_cooldowns`: cooldown rows churn at request rate, so the snapshot
/// serves them from its stored timestamps and only rebuilds them on a short
/// debounce — a new cooldown becomes visible within ~50ms instead of
/// forcing a full 8k-model rebuild per failed request.
static ROUTING_CONFIG_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static ROUTING_COOLDOWN_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn routing_config_epoch() -> u64 {
    ROUTING_CONFIG_EPOCH.load(std::sync::atomic::Ordering::Acquire)
}

pub fn routing_cooldown_epoch() -> u64 {
    ROUTING_COOLDOWN_EPOCH.load(std::sync::atomic::Ordering::Acquire)
}

pub(crate) fn bump_routing_config_epoch() {
    ROUTING_CONFIG_EPOCH.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
}

pub(crate) fn bump_routing_cooldown_epoch() {
    ROUTING_COOLDOWN_EPOCH.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
}

/// Writer-lock budget for hot-path operations.
///
/// Bounded at a 100ms ceiling so that long-running operations (e.g. heavy admin
/// queries or background compaction) cannot stall latency-critical requests.
/// In the modern architecture, high-throughput writes such as usage records
/// are admitted through the persistent FIFO usage journal with backpressure
/// rather than silently dropping usage data.
pub const HOT_PATH_LOCK_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(100);

/// Writer-lock budget for admin/dashboard queries. Longer than the hot path
/// because the operator explicitly asked for the result.
pub const ADMIN_LOCK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Reason a `try_lock` returned `None` instead of a guard. Used by callers
/// to log and record lock-acquisition timeouts for bounded backoff.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockTimeout {
    Hot,
    Admin,
}

impl std::fmt::Debug for DbPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DbPool").finish_non_exhaustive()
    }
}

impl DbPool {
    /// Open (or create) the SQLite database at `path`, configure pragmas and
    /// return a ready pool. Run migrations on the writer before querying.
    ///
    /// `with_busy_retry` wraps the whole open path: when another process holds
    /// the DB file lock (e.g. a crash-restart loop where the previous instance
    /// never released the writer mutex), `Connection::open_with_flags` can
    /// surface `SQLITE_BUSY` once `busy_timeout` elapses. Retrying with
    /// 50ms+100ms backoff covers the handover window without making real
    /// failures noisy.
    pub fn open(path: &Path) -> Result<Self> {
        Self::open_with_readers(path, 0)
    }

    pub fn open_with_readers(path: &Path, reader_count: usize) -> Result<Self> {
        Self::open_with_options(path, reader_count, SqliteSynchronous::Full)
    }

    /// Open (or create) the SQLite database at `path` with explicit reader count
    /// and `SqliteSynchronous` durability pragma policy.
    ///
    /// Durability note: `SqliteSynchronous::Full` issues an fsync on every
    /// transaction commit as well as on WAL checkpoints. However, durability
    /// ultimately depends on the underlying storage honoring fsync/flush commands;
    /// it does not grant absolute immunity to power loss.
    pub fn open_with_options(
        path: &Path,
        reader_count: usize,
        synchronous: SqliteSynchronous,
    ) -> Result<Self> {
        if reader_count > 32 {
            return Err(CoreError::Config(
                "SQLite reader count must be between 0 and 32".into(),
            ));
        }
        let readers = if reader_count == 0 {
            std::thread::available_parallelism()
                .map_or(2, std::num::NonZeroUsize::get)
                .clamp(2, 8)
        } else {
            reader_count
        };
        with_busy_retry("DbPool::open", || {
            Self::open_inner(path, readers, synchronous)
        })
        .inspect_err(|e| {
            tracing::error!(
                path = %path.display(),
                error = %e,
                "DbPool::open failed (including BUSY retries)",
            );
        })
    }

    /// Builds the pool. Public callers go through [`DbPool::open`] or [`DbPool::open_with_options`],
    /// which wrap this in `with_busy_retry`.
    fn open_inner(path: &Path, num_readers: usize, synchronous: SqliteSynchronous) -> Result<Self> {
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE;

        let mut writer = Connection::open_with_flags(path, flags).map_err(
            crate::error::map_db_error_ctx(format!("open {}", path.display())),
        )?;

        // ROOT FIX (world-readable payment data, audit A6-03): SQLite
        // creates the file with the process umask (typically 0644). The DB
        // holds the complete payment dossier — payer emails, amounts, order
        // states, tx hashes, receipt hashes, key hashes and the minted-key
        // ciphertexts — so it must not be readable by every local user,
        // exactly like the master key file (which already enforces 0600).
        // WAL and -shm are created lazily by SQLite; tighten whatever
        // exists now and let the sidecars inherit at creation via the
        // tightened directory-checked default (they are recreated per
        // session and re-tightened on every open).
        restrict_db_file_permissions(path);

        configure_temp_dir(&writer, path);
        configure_connection(&writer, true, synchronous)?;

        // Commit hook bumps the pool epoch so read-side caches can tell a
        // write happened without polling `PRAGMA data_version` (which only
        // sees external commits).
        let epoch = Arc::new(std::sync::atomic::AtomicU64::new(0));
        install_cache_hooks(&mut writer, &epoch);

        // Extra handles on the same file keep mutex contention off the
        // high-throughput API endpoints.
        let mut readers = Vec::with_capacity(num_readers);
        for i in 0..num_readers {
            let reader = open_and_configure_reader(path, flags, i, synchronous, "open")?;
            readers.push(Arc::new(Mutex::new(reader)));
        }

        // External-commit probe. If it cannot be opened the pool still
        // works; the caches just fall back to the mtime heuristic.
        let probe = open_and_configure_probe(path, flags, synchronous, "open")
            .ok()
            .map(|c| Arc::new(Mutex::new(c)));

        let mut wal_os = path.as_os_str().to_os_string();
        wal_os.push("-wal");
        let wal_path: Arc<Path> = Arc::from(std::path::Path::new(&wal_os));
        let path_str: Arc<str> = Arc::from(path.to_string_lossy().as_ref());

        Ok(Self {
            writer: Arc::new(Mutex::new(writer)),
            readers: Arc::new(readers),
            next_reader: Arc::new(AtomicUsize::new(0)),
            read_admission: Arc::new(tokio::sync::Semaphore::new(num_readers)),
            write_admission: Arc::new(tokio::sync::Semaphore::new(1)),
            path: Arc::from(path),
            wal_path,
            path_str,
            synchronous,
            epoch,
            probe,
            _cleanup: None,
        })
    }

    /// Isolated test pool on a temporary directory with all migrations
    /// applied. The directory is cleaned up on drop.
    pub fn test_pool() -> Result<Self> {
        Self::test_pool_with_prefix("openproxy-test")
    }

    /// Isolated test pool under a custom directory prefix.
    pub fn test_pool_with_prefix(prefix: &str) -> Result<Self> {
        let temp_dir = Arc::new(
            crate::testing::TempDir::new(prefix)
                .map_err(|e| openproxy_types::error::CoreError::Internal(e.to_string()))?,
        );
        let db_path = temp_dir.path().join("test.db");
        std::fs::copy(crate::testing::migrated_template_path(), &db_path)
            .map_err(|e| openproxy_types::error::CoreError::Internal(e.to_string()))?;
        let pool = Self::open_with_options(&db_path, 2, SqliteSynchronous::Normal)?;
        Ok(Self {
            writer: pool.writer,
            readers: pool.readers,
            next_reader: pool.next_reader,
            read_admission: pool.read_admission,
            write_admission: pool.write_admission,
            path: pool.path,
            wal_path: pool.wal_path,
            path_str: pool.path_str,
            synchronous: pool.synchronous,
            epoch: pool.epoch,
            probe: pool.probe,
            _cleanup: Some(temp_dir),
        })
    }

    #[inline]
    fn get_reader_idx(&self) -> usize {
        self.next_reader.fetch_add(1, Ordering::Relaxed) % self.readers.len()
    }

    /// Acquire the serialized writer. Blocks until the previous writer is released.
    pub fn writer(&self) -> WriterGuard<'_> {
        #[cfg(feature = "sql-profile")]
        let start = std::time::Instant::now();
        let guard = self.writer.lock();
        #[cfg(feature = "sql-profile")]
        crate::sql_profile::record_lock_wait(crate::sql_profile::LockKind::Writer, start.elapsed());
        guard
    }

    /// Try to acquire the writer lock for at most `timeout`, returning `None`
    /// on expiry and leaving the drop/retry/503 decision to the caller. Bounded
    /// this way, a long admin query holding the writer cannot freeze the hot
    /// path indefinitely.
    pub fn try_writer_for(&self, timeout: std::time::Duration) -> Option<WriterGuard<'_>> {
        self.writer.try_lock_for(timeout)
    }

    /// Clone the writer mutex's [`Arc`] handle, for long-lived consumers (e.g.
    /// [`crate::pipeline::Pipeline`]) that lock the connection repeatedly and
    /// move the handle into spawned tasks. Every `lock()` still serializes.
    ///
    /// NOTE: Locking directly on the returned `Arc<Mutex<Connection>>` bypasses
    /// `DbPool::writer()` and its `sql-profile` lock acquisition instrumentation.
    /// Pipeline components monitor and measure this lock wait separately.
    pub fn writer_arc(&self) -> Arc<Mutex<Connection>> {
        Arc::clone(&self.writer)
    }

    /// Acquire the serialized writer with an owned guard backed by Arc.
    pub fn writer_guard(&self) -> ArcWriterGuard {
        #[cfg(feature = "sql-profile")]
        let start = std::time::Instant::now();
        let guard = self.writer.lock_arc();
        #[cfg(feature = "sql-profile")]
        crate::sql_profile::record_lock_wait(crate::sql_profile::LockKind::Writer, start.elapsed());
        guard
    }

    #[inline]
    fn reader_backoff(spins: &mut u32, max_sleep: Option<std::time::Duration>) {
        if *spins < 8 {
            for _ in 0..(1 << *spins) {
                std::hint::spin_loop();
            }
        } else if *spins < 16 {
            std::thread::yield_now();
        } else {
            let micros = (50 * (1 << (*spins - 16).min(4))).min(500);
            let mut dur = std::time::Duration::from_micros(micros);
            if let Some(max) = max_sleep {
                dur = dur.min(max);
            }
            std::thread::sleep(dur);
        }
        *spins = spins.saturating_add(1);
    }

    fn acquire_reader<'a, G>(
        &'a self,
        mut try_acquire: impl FnMut(&'a Arc<Mutex<Connection>>) -> Option<G>,
    ) -> G {
        #[cfg(feature = "sql-profile")]
        let start = std::time::Instant::now();
        let n = self.readers.len();
        let mut spins = 0u32;
        loop {
            let start_idx = self.get_reader_idx();
            for offset in 0..n {
                let idx = (start_idx + offset) % n;
                if let Some(guard) = try_acquire(&self.readers[idx]) {
                    #[cfg(feature = "sql-profile")]
                    crate::sql_profile::record_lock_wait(
                        crate::sql_profile::LockKind::Reader,
                        start.elapsed(),
                    );
                    return guard;
                }
            }
            Self::reader_backoff(&mut spins, None);
        }
    }

    /// Acquire the serialized reader with an owned guard backed by Arc. Scans
    /// readers non-blockingly with adaptive backoff, so a busy reader cannot
    /// cause Head-of-Line blocking or a deadlock.
    pub fn reader_guard(&self) -> ArcReaderGuard {
        self.acquire_reader(Mutex::try_lock_arc)
    }

    /// Acquire the serialized reader. Blocks until a reader is released.
    /// Performs an opportunistic non-blocking scan across readers with adaptive
    /// backoff to prevent Head-of-Line blocking or deadlocks on busy readers.
    pub fn reader(&self) -> ReaderGuard<'_> {
        self.acquire_reader(|m| m.try_lock())
    }

    /// Try to acquire the reader lock for at most `timeout` (blocking).
    /// Returns `None` if the lock could not be acquired in time — the
    /// caller decides what to do. Performs an opportunistic non-blocking
    /// scan across all readers with adaptive backoff until acquired or timed out.
    pub fn try_reader_for(&self, timeout: std::time::Duration) -> Option<ReaderGuard<'_>> {
        let n = self.readers.len();
        let deadline = std::time::Instant::now() + timeout;
        let mut spins = 0u32;
        loop {
            let start = self.get_reader_idx();
            for offset in 0..n {
                let idx = (start + offset) % n;
                if let Some(guard) = self.readers[idx].try_lock() {
                    return Some(guard);
                }
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                return None;
            }
            Self::reader_backoff(&mut spins, Some(deadline - now));
        }
    }

    /// Run a closure against the serialized writer connection.
    pub fn with_conn<F, R>(&self, f: F) -> R
    where
        F: FnOnce(&Connection) -> R,
    {
        let guard = self.writer.lock();
        f(&guard)
    }

    /// Execute a read-only closure on a background thread via `tokio::task::spawn_blocking`,
    /// acquiring a reader guard within that thread. Prevents retaining locks across `.await` points.
    pub async fn spawn_read<F, R>(&self, f: F) -> std::result::Result<R, CoreError>
    where
        F: FnOnce(&Connection) -> std::result::Result<R, CoreError> + Send + 'static,
        R: Send + 'static,
    {
        // Queue asynchronously before occupying a blocking thread. Keep the
        // permit inside the closure: cancelling the future cannot release it
        // while a non-cancellable SQLite operation is still running.
        let permit = Arc::clone(&self.read_admission)
            .acquire_owned()
            .await
            .map_err(|e| CoreError::Internal(format!("read admission: {e}")))?;
        let pool = self.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let guard = pool.reader();
            f(&guard)
        })
        .await
        .map_err(|e| CoreError::Internal(format!("spawn_read join error: {e}")))?
    }

    /// Execute a write on the blocking pool after asynchronous admission.
    /// Only one admitted write per pool occupies a blocking worker. Tokio
    /// reuses its threads; queued writers do not each consume a thread.
    /// The closure owns the permit so cancellation cannot admit another write
    /// while the non-cancellable operation is still running.
    pub async fn spawn_write<F, R>(&self, f: F) -> std::result::Result<R, CoreError>
    where
        F: FnOnce(&mut Connection) -> std::result::Result<R, CoreError> + Send + 'static,
        R: Send + 'static,
    {
        let permit = Arc::clone(&self.write_admission)
            .acquire_owned()
            .await
            .map_err(|e| CoreError::Internal(format!("write admission: {e}")))?;
        let pool = self.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let mut guard = pool.writer();
            f(&mut guard)
        })
        .await
        .map_err(|e| CoreError::Internal(format!("spawn_write join error: {e}")))?
    }

    /// Execute a read-only closure on the blocking pool, acquiring a reader lock
    /// with a bounded `timeout` via [`Self::try_reader_for`].
    pub async fn spawn_read_with_timeout<T, F>(
        self: &Arc<Self>,
        timeout: std::time::Duration,
        op: &'static str,
        f: F,
    ) -> openproxy_types::Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&Connection) -> openproxy_types::Result<T> + Send + 'static,
    {
        let deadline = std::time::Instant::now() + timeout;
        let permit =
            tokio::time::timeout(timeout, Arc::clone(&self.read_admission).acquire_owned())
                .await
                .map_err(|_| {
                    CoreError::Internal(format!("{op}: timed out waiting for db reader lock"))
                })?
                .map_err(|e| CoreError::Internal(format!("{op} read admission: {e}")))?;
        let pool = Arc::clone(self);
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            let guard = pool.try_reader_for(remaining).ok_or_else(|| {
                CoreError::Internal(format!("{op}: timed out waiting for db reader lock"))
            })?;
            f(&guard)
        })
        .await
        .map_err(|e| CoreError::Internal(format!("{op} join error: {e}")))?
    }

    /// Execute a write closure on the blocking pool, acquiring the writer lock
    /// with a bounded `timeout` via [`Self::try_writer_for`].
    pub async fn spawn_write_with_timeout<T, F>(
        self: &Arc<Self>,
        timeout: std::time::Duration,
        op: &'static str,
        f: F,
    ) -> openproxy_types::Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> openproxy_types::Result<T> + Send + 'static,
    {
        let deadline = std::time::Instant::now() + timeout;
        let permit =
            tokio::time::timeout(timeout, Arc::clone(&self.write_admission).acquire_owned())
                .await
                .map_err(|_| {
                    CoreError::Internal(format!("{op}: timed out waiting for db writer lock"))
                })?
                .map_err(|e| CoreError::Internal(format!("{op} write admission: {e}")))?;
        let pool = Arc::clone(self);
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            let mut guard = pool.try_writer_for(remaining).ok_or_else(|| {
                CoreError::Internal(format!("{op}: timed out waiting for db writer lock"))
            })?;
            f(&mut guard)
        })
        .await
        .map_err(|e| CoreError::Internal(format!("{op} join error: {e}")))?
    }

    /// Number of reader handles in the pool.
    pub fn reader_count(&self) -> usize {
        self.readers.len()
    }

    /// Returns the SQLite synchronous durability policy configured for this pool.
    pub fn synchronous(&self) -> SqliteSynchronous {
        self.synchronous
    }

    /// Access the underlying filesystem path of the SQLite database file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Pre-computed string representation of the SQLite database path for
    /// zero-allocation snapshot cache lookups.
    #[inline]
    pub fn path_str(&self) -> &str {
        &self.path_str
    }

    /// Epoch bumped by the writer's commit hook. Cheap read-side cache
    /// invalidation: `load + compare` replaces a `PRAGMA data_version`
    /// round-trip and also sees commits made by this process.
    pub fn write_epoch(&self) -> u64 {
        self.epoch.load(std::sync::atomic::Ordering::Acquire)
    }

    /// External-writer probe: the modification times of the database file and
    /// its WAL. The writer's update/commit hooks only observe commits made
    /// through this pool — an `sqlite3` CLI session, a backup restore, or a
    /// second process writes the same file without touching our epochs. A
    /// pair of `stat` calls (~200ns) per request closes that hole: caches key
    /// on this value alongside the epochs and rebuild when either moves.
    ///
    /// WAL mode writes go to `<db>-wal`, not the main file, until a
    /// checkpoint — so both mtimes must be tracked. A missing WAL (fresh DB,
    /// just-checkpointed) reports 0 and is fine.
    #[inline]
    pub fn file_version(&self) -> (u64, u64) {
        #[inline]
        fn mtime_nanos(p: &std::path::Path) -> u64 {
            std::fs::metadata(p)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos() as u64)
        }
        (mtime_nanos(&self.path), mtime_nanos(&self.wal_path))
    }

    /// `PRAGMA data_version` read on the dedicated probe connection: moves
    /// only when a commit lands through *another* connection or process.
    /// Returns `None` when the probe could not be opened — callers then
    /// treat any file change as potentially external (conservative rebuild).
    /// Costs one short lock + one cached PRAGMA query; call it only when the
    /// cheaper `file_version`/`write_epoch` pair is ambiguous, never per
    /// request unconditionally.
    pub fn external_version(&self) -> Option<u64> {
        self.probe
            .as_ref()
            .and_then(|p| p.try_lock())
            .and_then(|c| {
                c.pragma_query_value(None, "data_version", |r| r.get::<_, i64>(0))
                    .ok()
                    .map(|v| v.max(0) as u64)
            })
    }

    /// Reopen ALL connections (writer + readers) against the database file.
    ///
    /// Closes every existing `rusqlite::Connection` and opens a fresh one
    /// in place, keeping the same `DbPool`. Needed after a VACUUM that changes
    /// the file structure, or after an offline repair: the long-lived
    /// connections hold page caches referencing pages the rebuilt file no
    /// longer has. The new connections see the current on-disk state (fresh
    /// page cache, schema and prepared-statement cache).
    ///
    /// Acquires each connection lock in sequence (writer then readers) to swap
    /// in the freshly opened handles; callers must NOT hold the writer lock
    /// or any reader locks when calling this to prevent deadlocks.
    pub fn reopen(&self) -> Result<()> {
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE;

        let mut new_writer = Connection::open_with_flags(&*self.path, flags).map_err(
            crate::error::map_db_error_ctx(format!("reopen writer {}", self.path.display())),
        )?;
        configure_connection(&new_writer, true, self.synchronous)?;
        install_cache_hooks(&mut new_writer, &self.epoch);

        let mut new_readers = Vec::with_capacity(self.readers.len());
        for (i, _) in self.readers.iter().enumerate() {
            new_readers.push(open_and_configure_reader(
                &self.path,
                flags,
                i,
                self.synchronous,
                "reopen",
            )?);
        }

        *self.writer.lock() = new_writer;
        for (slot, new_r) in self.readers.iter().zip(new_readers) {
            *parking_lot::Mutex::lock(slot) = new_r;
        }
        // The probe connection is a separate handle on the same file; swap
        // it too so post-VACUUM probes keep working.
        if let Some(probe) = &self.probe
            && let Ok(new_probe) =
                open_and_configure_probe(&self.path, flags, self.synchronous, "reopen")
        {
            *probe.lock() = new_probe;
        }

        tracing::info!("DbPool: reopened all connections (writer + readers)");
        Ok(())
    }

    /// Open an *additional* `Connection` to the same SQLite file configured with the pool's policy.
    pub fn open_connection(&self) -> Result<Connection> {
        let flags = OpenFlags::SQLITE_OPEN_READ_WRITE;
        let conn = Connection::open_with_flags(self.path.as_ref(), flags).map_err(|e| {
            CoreError::Database {
                message: format!("open extra connection {}: {}", self.path.display(), e),
                source: Some(std::sync::Arc::new(e)),
            }
        })?;
        configure_connection(&conn, false, self.synchronous)?;
        Ok(conn)
    }

    /// Flush prepared statement caches and run PRAGMA shrink_memory on writer,
    /// all readers, and the probe connection, then release global SQLite memory.
    pub fn shrink_memory(&self) {
        if let Some(w) = self.try_writer_for(std::time::Duration::from_millis(100)) {
            w.flush_prepared_statement_cache();
            let _ = w.execute_batch("PRAGMA shrink_memory;");
        }
        for r_mutex in self.readers.as_ref() {
            if let Some(r) = r_mutex.try_lock_for(std::time::Duration::from_millis(50)) {
                r.flush_prepared_statement_cache();
                let _ = r.execute_batch("PRAGMA shrink_memory;");
            }
        }
        if let Some(probe) = &self.probe
            && let Some(p) = probe.try_lock_for(std::time::Duration::from_millis(50))
        {
            p.flush_prepared_statement_cache();
            let _ = p.execute_batch("PRAGMA shrink_memory;");
        }
        // SAFETY: `sqlite3_release_memory` is thread-safe in SQLite's default
        // serialized mode and only attempts to reclaim unused heap memory.
        unsafe {
            rusqlite::ffi::sqlite3_release_memory(i32::MAX);
        }
    }

    /// Run PRAGMA wal_checkpoint(TRUNCATE) on writer.
    pub fn checkpoint_wal(&self) {
        if let Some(w) = self.try_writer_for(std::time::Duration::from_millis(500)) {
            let _ = w.pragma_update(None, "wal_checkpoint", "TRUNCATE");
        }
    }
}

/// RAII guard for a SQLite `SAVEPOINT` used when [`immediate_transaction`] is
/// invoked while `conn` is already inside an outer transaction
/// (`!conn.is_autocommit()`). Dropping without calling [`Self::commit`] rolls
/// back only the nested mutations while leaving the outer transaction intact.
struct NestedSavepoint<'a> {
    conn: &'a Connection,
    id: u64,
    committed: bool,
}

impl<'a> NestedSavepoint<'a> {
    fn new(conn: &'a Connection) -> openproxy_types::Result<Self> {
        static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let id = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let sql = StackSql::format_savepoint_cmd("SAVEPOINT", id);
        conn.execute_batch(sql.as_str())
            .map_err(crate::error::map_db_error)?;
        Ok(Self {
            conn,
            id,
            committed: false,
        })
    }

    fn commit(mut self) -> openproxy_types::Result<()> {
        let sql = StackSql::format_savepoint_cmd("RELEASE SAVEPOINT", self.id);
        self.conn
            .execute_batch(sql.as_str())
            .map_err(crate::error::map_db_error)?;
        self.committed = true;
        Ok(())
    }
}

impl Drop for NestedSavepoint<'_> {
    fn drop(&mut self) {
        if !self.committed {
            let rb = StackSql::format_savepoint_cmd("ROLLBACK TO SAVEPOINT", self.id);
            let _ = self.conn.execute_batch(rb.as_str());
            let rel = StackSql::format_savepoint_cmd("RELEASE SAVEPOINT", self.id);
            let _ = self.conn.execute_batch(rel.as_str());
        }
    }
}

/// Execute `f` atomically on `conn`.
///
/// - When `conn.is_autocommit()` is true, opens an `IMMEDIATE` transaction and
///   commits it on `Ok` (rolling back automatically on `Err` or panic).
/// - When `conn` is already inside a caller-owned transaction, wraps `f` in a
///   re-entrant `SAVEPOINT` so failures roll back only the nested work without
///   aborting the outer transaction.
pub fn immediate_transaction<T, F>(conn: &Connection, f: F) -> openproxy_types::Result<T>
where
    F: FnOnce(&Connection) -> openproxy_types::Result<T>,
{
    if conn.is_autocommit() {
        let tx =
            rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)
                .map_err(crate::error::map_db_error)?;
        let result = f(&tx)?;
        tx.commit().map_err(crate::error::map_db_error)?;
        Ok(result)
    } else {
        let sp = NestedSavepoint::new(conn)?;
        let result = f(conn)?;
        sp.commit()?;
        Ok(result)
    }
}

#[cfg(test)]
#[path = "../tests/unit/conn__tests.rs"]
mod tests;
