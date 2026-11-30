use openproxy_types::Result;
use openproxy_types::error::CoreError;
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DbErrorKind {
    #[error("unique constraint violation")]
    UniqueViolation,
    #[error("foreign key constraint violation")]
    ForeignKeyViolation,
    #[error("check constraint violation")]
    CheckViolation,
    #[error("database busy or locked")]
    BusyOrLocked,
    #[error("database is corrupt")]
    Corrupt,
    #[error("other database error")]
    Other,
}

pub fn classify_sqlite_error(err: &rusqlite::Error) -> DbErrorKind {
    let rusqlite::Error::SqliteFailure(ffi_err, msg) = err else {
        return DbErrorKind::Other;
    };

    classify_extended_code(ffi_err.extended_code)
        .unwrap_or_else(|| classify_primary_code(ffi_err.code, msg.as_deref()))
}

fn classify_extended_code(code: std::ffi::c_int) -> Option<DbErrorKind> {
    match code {
        rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE | rusqlite::ffi::SQLITE_CONSTRAINT_PRIMARYKEY => {
            Some(DbErrorKind::UniqueViolation)
        }
        rusqlite::ffi::SQLITE_CONSTRAINT_FOREIGNKEY => Some(DbErrorKind::ForeignKeyViolation),
        rusqlite::ffi::SQLITE_CONSTRAINT_CHECK => Some(DbErrorKind::CheckViolation),
        rusqlite::ffi::SQLITE_BUSY
        | rusqlite::ffi::SQLITE_LOCKED
        | rusqlite::ffi::SQLITE_BUSY_RECOVERY
        | rusqlite::ffi::SQLITE_BUSY_SNAPSHOT => Some(DbErrorKind::BusyOrLocked),
        rusqlite::ffi::SQLITE_CORRUPT
        | rusqlite::ffi::SQLITE_NOTADB
        | rusqlite::ffi::SQLITE_CORRUPT_VTAB
        | rusqlite::ffi::SQLITE_CORRUPT_SEQUENCE
        | rusqlite::ffi::SQLITE_CORRUPT_INDEX => Some(DbErrorKind::Corrupt),
        _ => None,
    }
}

fn classify_primary_code(code: rusqlite::ErrorCode, msg: Option<&str>) -> DbErrorKind {
    match code {
        rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked => {
            DbErrorKind::BusyOrLocked
        }
        rusqlite::ErrorCode::DatabaseCorrupt | rusqlite::ErrorCode::NotADatabase => {
            DbErrorKind::Corrupt
        }
        rusqlite::ErrorCode::ConstraintViolation => {
            msg.map_or(DbErrorKind::Other, classify_constraint_message)
        }
        _ => DbErrorKind::Other,
    }
}

fn classify_constraint_message(msg: &str) -> DbErrorKind {
    let contains_ignore_case = |needle: &str| {
        msg.as_bytes()
            .windows(needle.len())
            .any(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
    };

    if contains_ignore_case("FOREIGN KEY") {
        DbErrorKind::ForeignKeyViolation
    } else if contains_ignore_case("UNIQUE") || contains_ignore_case("PRIMARY KEY") {
        DbErrorKind::UniqueViolation
    } else if contains_ignore_case("CHECK") {
        DbErrorKind::CheckViolation
    } else {
        DbErrorKind::Other
    }
}

pub fn map_constraint_error(err: rusqlite::Error, fk_msg: &str, unique_msg: &str) -> CoreError {
    match classify_sqlite_error(&err) {
        DbErrorKind::ForeignKeyViolation => CoreError::Validation(fk_msg.to_string()),
        DbErrorKind::UniqueViolation => CoreError::Validation(unique_msg.to_string()),
        DbErrorKind::CheckViolation => {
            CoreError::Validation(format!("check constraint violation: {err}"))
        }
        _ => map_db_error(err),
    }
}

pub fn map_db_error<E: std::error::Error + Send + Sync + 'static>(e: E) -> CoreError {
    CoreError::Database {
        message: e.to_string(),
        source: Some(Arc::new(e)),
    }
}

pub fn map_db_error_ctx<E: std::error::Error + Send + Sync + 'static>(
    ctx: impl Into<String>,
) -> impl FnOnce(E) -> CoreError {
    let c = ctx.into();
    move |e| CoreError::Database {
        message: format!("{c}: {e}"),
        source: Some(Arc::new(e)),
    }
}

/// Returns true if the error is a transient SQLite BUSY/LOCKED condition.
///
/// Inspects `CoreError::Database.source` and re-classifies the inner
/// `rusqlite::Error` via `classify_sqlite_error`. Returns false for
/// any other error variant or for `Database` errors whose source is
/// not a `rusqlite::Error` (e.g. a higher-level wrapper).
///
/// Use this from retry wrappers to decide whether a failed query is
/// safe to retry without changing the observable behavior of
/// non-transient errors (constraint violations, schema mismatches,
/// IO failures, etc.).
pub fn is_sqlite_busy(err: &openproxy_types::error::CoreError) -> bool {
    let CoreError::Database {
        source: Some(src), ..
    } = err
    else {
        return false;
    };
    src.downcast_ref::<rusqlite::Error>()
        .is_some_and(|r| classify_sqlite_error(r) == DbErrorKind::BusyOrLocked)
}

/// Backoff schedule for SQLite BUSY retries. Four attempts total: at
/// `t=0` (initial), then `50ms`, `100ms`, then `250ms`.
pub const BUSY_RETRY_DELAYS: [Duration; 3] = [
    Duration::from_millis(50),
    Duration::from_millis(100),
    Duration::from_millis(250),
];

/// Execute an operation with automatic retry on transient SQLite BUSY/LOCKED errors.
///
/// Intended for use from blocking contexts (e.g. within `spawn_blocking` or thread pools).
/// At most 4 total attempts are made.
pub fn with_busy_retry<T, F>(op: &str, mut f: F) -> Result<T>
where
    F: FnMut() -> Result<T>,
{
    let mut attempt: usize = 0;
    loop {
        match f() {
            Ok(val) => return Ok(val),
            Err(e) if is_sqlite_busy(&e) && attempt < BUSY_RETRY_DELAYS.len() => {
                let delay = BUSY_RETRY_DELAYS[attempt];
                tracing::debug!(
                    op = op,
                    attempt = attempt + 1,
                    delay_ms = delay.as_millis() as u64,
                    "sqlite busy, retrying",
                );
                std::thread::sleep(delay);
                attempt += 1;
            }
            Err(e) => {
                if is_sqlite_busy(&e) {
                    tracing::warn!(
                        op = op,
                        attempts = attempt + 1,
                        "sqlite busy, retries exhausted",
                    );
                }
                return Err(e);
            }
        }
    }
}

#[cfg(test)]
#[path = "../tests/unit/error.rs"]
mod tests;
