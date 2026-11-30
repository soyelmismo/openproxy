//! Test-only and testing utilities for isolated SQLite databases,
//! temporary directories with RAII cleanup, and seed helpers.

use rusqlite::Connection;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// RAII temporary directory that guarantees recursive deletion on drop.
#[derive(Debug)]
pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    /// Create a new uniquely named directory under [`std::env::temp_dir`].
    pub fn new(prefix: &str) -> std::io::Result<Self> {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let path = std::env::temp_dir().join(format!("{prefix}-{pid}-{nanos}-{n}"));
        std::fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    /// The absolute path to this temporary directory.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl AsRef<Path> for TempDir {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

impl std::ops::Deref for TempDir {
    type Target = Path;

    fn deref(&self) -> &Self::Target {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        if self.path.exists() && std::fs::remove_dir_all(&self.path).is_err() {
            std::thread::sleep(std::time::Duration::from_millis(10));
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }
}

/// Path to a cross-process pre-migrated SQLite template file keyed by
/// `MIGRATIONS_FINGERPRINT`. Built once per machine/schema hash via atomic
/// rename so both `cargo test` and per-process `cargo nextest` skip re-running
/// all 130+ SQL migrations on every test.
fn manifest_dir_short_hash() -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in env!("CARGO_MANIFEST_DIR").as_bytes() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

pub(crate) fn migrated_template_path() -> &'static Path {
    static TEMPLATE_PATH: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    TEMPLATE_PATH.get_or_init(|| {
        let dir_hash = format!("{:08x}", manifest_dir_short_hash() & 0xffff_ffff);
        let fp = crate::migrations::MIGRATIONS_FINGERPRINT;
        let target =
            std::env::temp_dir().join(format!("openproxy-schema-template-{dir_hash}-{fp}.db"));
        if std::fs::metadata(&target).is_ok_and(|m| m.len() > 0) {
            return target;
        }
        let pid = std::process::id();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let tmp = std::env::temp_dir().join(format!(
            "openproxy-schema-template-{dir_hash}-{fp}-{pid}-{nanos}.tmp"
        ));
        {
            let mut conn = match Connection::open(&tmp) {
                Ok(c) => c,
                Err(e) => panic!("open template db: {e}"),
            };
            let _ = conn.execute_batch("PRAGMA journal_mode = DELETE; PRAGMA synchronous = OFF;");
            if let Err(e) = crate::migrations::run(&mut conn) {
                let _ = std::fs::remove_file(&tmp);
                panic!("run template migrations: {e}");
            }
        }
        if let Err(e) = std::fs::rename(&tmp, &target) {
            let _ = std::fs::remove_file(&tmp);
            assert!(
                std::fs::metadata(&target).is_ok_and(|m| m.len() > 0),
                "rename template db: {e}"
            );
        }
        target
    })
}

/// Open a fresh in-memory SQLite database with all migrations applied.
/// Copies from the pre-migrated template via SQLite's online backup API
/// (~0.3 ms vs ~100 ms running all migrations from scratch).
/// Every test gets its own completely isolated DB with zero shared state.
pub fn open_in_memory() -> Connection {
    static TEMPLATE_MEM: std::sync::OnceLock<parking_lot::Mutex<Connection>> =
        std::sync::OnceLock::new();
    let template_lock = TEMPLATE_MEM.get_or_init(|| {
        let template_path = migrated_template_path();
        let src_disk = match Connection::open_with_flags(
            template_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        ) {
            Ok(c) => c,
            Err(e) => panic!("open template db for memory seed: {e}"),
        };
        let mut mem = match Connection::open_in_memory() {
            Ok(c) => c,
            Err(e) => panic!("open template in-memory db: {e}"),
        };
        {
            let backup = match rusqlite::backup::Backup::new(&src_disk, &mut mem) {
                Ok(b) => b,
                Err(e) => panic!("init disk-to-memory template backup: {e}"),
            };
            if let Err(e) = backup.run_to_completion(i32::MAX, std::time::Duration::ZERO, None) {
                panic!("copy disk template to memory: {e}");
            }
        }
        parking_lot::Mutex::new(mem)
    });

    let mut dest = match Connection::open_in_memory() {
        Ok(c) => c,
        Err(e) => panic!("open in-memory db: {e}"),
    };
    {
        let src = template_lock.lock();
        let backup = match rusqlite::backup::Backup::new(&src, &mut dest) {
            Ok(b) => b,
            Err(e) => panic!("init in-memory template backup: {e}"),
        };
        if let Err(e) = backup.run_to_completion(i32::MAX, std::time::Duration::ZERO, None) {
            panic!("copy in-memory template db: {e}");
        }
    }
    if let Err(e) = dest.execute_batch("PRAGMA foreign_keys = ON;") {
        panic!("enable foreign_keys on in-memory db: {e}");
    }
    dest
}

/// Seed the `providers` row required by the
/// `accounts.provider_id NOT NULL REFERENCES providers(id)` FK
/// constraint declared in `migrations/000019_add_oauth_support.sql`.
/// Tests that `INSERT INTO accounts` MUST call this first.
pub fn seed_antigravity_provider(conn: &Connection) {
    if let Err(e) = conn.execute(
        "INSERT INTO providers (id, name, base_url, auth_type, format) \
         VALUES ('antigravity', 'Antigravity', 'https://example.com', \
                 'oauth', 'openai')",
        [],
    ) {
        panic!("seed antigravity provider: {e}");
    }
}

/// Create a fresh isolated test pool with all migrations applied.
/// Returns both the pool and the path to its SQLite database file.
pub fn fresh_pool() -> (crate::conn::DbPool, PathBuf) {
    fresh_pool_with_prefix("openproxy-test")
}

/// Create a fresh isolated test pool with a custom prefix.
pub fn fresh_pool_with_prefix(prefix: &str) -> (crate::conn::DbPool, PathBuf) {
    let pool = match crate::conn::DbPool::test_pool_with_prefix(prefix) {
        Ok(p) => p,
        Err(e) => panic!("open test db pool: {e}"),
    };
    let path = pool.path().to_path_buf();
    (pool, path)
}

/// Create a fresh isolated test pool and return only the [`crate::conn::DbPool`].
pub fn fresh_pool_only() -> crate::conn::DbPool {
    fresh_pool().0
}

#[cfg(test)]
#[path = "../tests/unit/testing.rs"]
mod tests;
