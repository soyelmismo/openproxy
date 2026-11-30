//! Opt-in process-wide SQL statement counters and lock duration profiler.
//! Never enabled in normal builds.
//! Counts executed statements, execution durations and lock acquisition wait times,
//! not guessed query counts.

#[cfg(feature = "sql-profile")]
use rusqlite::trace::{TraceEvent, TraceEventCodes};
use serde::Serialize;
use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

static ACTIVE: AtomicBool = AtomicBool::new(false);
static STATEMENT_COUNTS: Mutex<BTreeMap<String, u64>> = Mutex::new(BTreeMap::new());
static SQL_PROFILES: Mutex<BTreeMap<String, DurationHistogram>> = Mutex::new(BTreeMap::new());
static LOCK_PROFILES: Mutex<BTreeMap<String, DurationHistogram>> = Mutex::new(BTreeMap::new());

const MAX_SQL_ENTRIES: usize = 512;
use openproxy_types::{Log2Histogram, NUM_LOG2_BUCKETS};

/// Lock kinds measured during DbPool acquisition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockKind {
    Reader,
    Writer,
}

impl LockKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Reader => "reader",
            Self::Writer => "writer",
        }
    }
}

/// Duration histogram in nanoseconds backed by [`openproxy_types::Log2Histogram`].
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct DurationHistogram {
    #[serde(flatten)]
    inner: Log2Histogram,
}

impl DurationHistogram {
    pub const fn new() -> Self {
        Self {
            inner: Log2Histogram::new(),
        }
    }

    pub fn record(&mut self, ns: u64) {
        self.inner.record(ns);
    }

    /// Upper bound estimate for a given percentile (e.g. 0.95 for p95, 0.99 for p99) in nanoseconds.
    /// Returns 0 if count == 0.
    pub fn percentile_upper_bound_ns(&self, p: f64) -> u64 {
        self.inner.percentile_upper_bound(p)
    }

    pub const fn count(&self) -> u64 {
        self.inner.count()
    }

    pub const fn total_ns(&self) -> u64 {
        self.inner.sum()
    }

    pub const fn min_ns(&self) -> Option<u64> {
        self.inner.min()
    }

    pub const fn max_ns(&self) -> Option<u64> {
        self.inner.max()
    }

    pub const fn buckets(&self) -> &[u64; NUM_LOG2_BUCKETS] {
        self.inner.buckets()
    }

    pub fn summarize(&self) -> DurationStats {
        DurationStats {
            count: self.count(),
            total_ns: self.total_ns(),
            min_ns: self.min_ns().unwrap_or(0),
            max_ns: self.max_ns().unwrap_or(0),
            p95_upper_bound_ns: self.percentile_upper_bound_ns(0.95),
            p99_upper_bound_ns: self.percentile_upper_bound_ns(0.99),
        }
    }
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct DurationStats {
    pub count: u64,
    pub total_ns: u64,
    pub min_ns: u64,
    pub max_ns: u64,
    pub p95_upper_bound_ns: u64,
    pub p99_upper_bound_ns: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct SqlProfileSummary {
    pub count: u64,
    pub total_ns: u64,
    pub min_ns: u64,
    pub max_ns: u64,
    pub p95_upper_bound_ns: u64,
    pub p99_upper_bound_ns: u64,
    pub histogram: DurationHistogram,
}

#[derive(Debug, Clone, Serialize)]
pub struct LockProfileSummary {
    pub count: u64,
    pub total_ns: u64,
    pub min_ns: u64,
    pub max_ns: u64,
    pub p95_upper_bound_ns: u64,
    pub p99_upper_bound_ns: u64,
    pub histogram: DurationHistogram,
}

#[derive(Debug, Clone, Serialize)]
pub struct Snapshot {
    /// Total statements counted.
    pub statements: u64,
    /// Statement counts indexed by prepared SQL template (max 512 entries).
    pub by_prepared_sql: BTreeMap<String, u64>,
    /// Execution duration metrics per prepared SQL statement template.
    pub profile_by_sql: BTreeMap<String, SqlProfileSummary>,
    /// Pool lock acquisition wait durations (reader / writer).
    pub locks: BTreeMap<String, LockProfileSummary>,
}

#[cfg(feature = "sql-profile")]
pub(crate) fn install(conn: &rusqlite::Connection) {
    let mask = TraceEventCodes::SQLITE_TRACE_STMT | TraceEventCodes::SQLITE_TRACE_PROFILE;
    conn.trace_v2(mask, Some(on_trace_event));
}

#[cfg(not(feature = "sql-profile"))]
pub(crate) fn install(_conn: &rusqlite::Connection) {}

#[cfg(feature = "sql-profile")]
fn on_trace_event(event: TraceEvent<'_>) {
    if !ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    match event {
        TraceEvent::Stmt(stmt, _) => {
            // sqlite3_sql, NOT expanded_sql: never collect bound credentials/payloads.
            let sql = stmt.sql();
            let mut counts = STATEMENT_COUNTS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !ACTIVE.load(Ordering::Relaxed) {
                return;
            }
            if counts.contains_key(sql.as_ref()) || counts.len() < MAX_SQL_ENTRIES {
                *counts.entry(sql.into_owned()).or_default() += 1;
            } else {
                *counts.entry("[other statements]".into()).or_default() += 1;
            }
        }
        TraceEvent::Profile(stmt, duration) => {
            let sql = stmt.sql();
            let ns = duration.as_nanos().min(u64::MAX as u128) as u64;
            let mut profiles = SQL_PROFILES
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !ACTIVE.load(Ordering::Relaxed) {
                return;
            }
            if profiles.contains_key(sql.as_ref()) || profiles.len() < MAX_SQL_ENTRIES {
                profiles.entry(sql.into_owned()).or_default().record(ns);
            } else {
                profiles
                    .entry("[other statements]".into())
                    .or_default()
                    .record(ns);
            }
        }
        _ => {}
    }
}

/// Internal API to record pool lock acquisition wait time.
/// Low-complexity inline fast exit when profile inactive.
#[inline]
pub fn record_lock_wait(kind: LockKind, elapsed: Duration) {
    if !ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    let ns = elapsed.as_nanos().min(u64::MAX as u128) as u64;
    let mut locks = LOCK_PROFILES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !ACTIVE.load(Ordering::Relaxed) {
        return;
    }
    locks
        .entry(kind.as_str().to_string())
        .or_default()
        .record(ns);
}

/// Start profiling. Clears counters, profiles and lock waits.
pub fn start() {
    STATEMENT_COUNTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear();
    SQL_PROFILES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear();
    LOCK_PROFILES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clear();
    ACTIVE.store(true, Ordering::Relaxed);
}

/// Stop profiling and return a frozen snapshot.
pub fn stop() -> Snapshot {
    ACTIVE.store(false, Ordering::Relaxed);
    let counts = STATEMENT_COUNTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let sql_profs = SQL_PROFILES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let lock_profs = LOCK_PROFILES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();

    let profile_by_sql = sql_profs
        .into_iter()
        .map(|(sql, hist)| {
            let stats = hist.summarize();
            (
                sql,
                SqlProfileSummary {
                    count: stats.count,
                    total_ns: stats.total_ns,
                    min_ns: stats.min_ns,
                    max_ns: stats.max_ns,
                    p95_upper_bound_ns: stats.p95_upper_bound_ns,
                    p99_upper_bound_ns: stats.p99_upper_bound_ns,
                    histogram: hist,
                },
            )
        })
        .collect();

    let locks = lock_profs
        .into_iter()
        .map(|(kind, hist)| {
            let stats = hist.summarize();
            (
                kind,
                LockProfileSummary {
                    count: stats.count,
                    total_ns: stats.total_ns,
                    min_ns: stats.min_ns,
                    max_ns: stats.max_ns,
                    p95_upper_bound_ns: stats.p95_upper_bound_ns,
                    p99_upper_bound_ns: stats.p99_upper_bound_ns,
                    histogram: hist,
                },
            )
        })
        .collect();

    Snapshot {
        statements: counts.values().sum(),
        by_prepared_sql: counts,
        profile_by_sql,
        locks,
    }
}

#[cfg(test)]
#[path = "../tests/unit/sql_profile.rs"]
mod tests;
