//! Time measurement helpers.

use std::sync::LazyLock;
use std::time::Instant;

static START: LazyLock<Instant> = LazyLock::new(Instant::now);

/// Returns monotonic milliseconds elapsed since proxy startup (always > 0).
#[inline]
pub fn now_ms() -> u64 {
    START.elapsed().as_millis() as u64 + 1
}

#[cfg(test)]
#[path = "../tests/unit/time.rs"]
mod tests;
